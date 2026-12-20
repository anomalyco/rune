use std::cell::Cell;
use std::sync::Arc;

use rune::{Env, Key, KeyEvent, Mods, Runtime, col};

use super::super::key::{HASHED_SRC_BYTES, PREFIX_COMPARED_BYTES, SOURCE_COPIED_BYTES};
use super::super::ref_def::REF_DEF_SCAN_BYTES;
use super::super::{
    CACHE, PARSES, STREAMS, bytes, doc_cached_verified, stream_cached_verified, stream_cached_with_meta,
    stream_cached_with_transform,
};
use super::{MAX_VERIFIED_ENTRIES, StreamResolution, VerifiedCache, VerifiedEntry, VerifiedSlotKey, resolve_stream};
use crate::markdown::cache::source::{AppendableSource, StreamSourceKey};
use crate::markdown::memo::precompute_block;
use crate::markdown::parser::parse_doc_with;
use crate::markdown::stream::parse_streaming_with;
use crate::markdown::{Block, Dialect, InputEdit, InputTransform, Markdown, MarkdownStyle};

#[derive(Clone, Copy, Debug)]
struct Counters {
    prefix_compared: usize,
    source_copied: usize,
    hashed: usize,
    ref_def_scanned: usize,
    parses: (usize, usize),
}

fn snap_counters() -> Counters {
    Counters {
        prefix_compared: PREFIX_COMPARED_BYTES.with(Cell::get),
        source_copied: SOURCE_COPIED_BYTES.with(Cell::get),
        hashed: HASHED_SRC_BYTES.with(Cell::get),
        ref_def_scanned: REF_DEF_SCAN_BYTES.with(Cell::get),
        parses: PARSES.with(Cell::get),
    }
}

fn diff_counters(before: Counters, after: Counters) -> Counters {
    Counters {
        prefix_compared: after.prefix_compared - before.prefix_compared,
        source_copied: after.source_copied - before.source_copied,
        hashed: after.hashed - before.hashed,
        ref_def_scanned: after.ref_def_scanned - before.ref_def_scanned,
        parses: (after.parses.0 - before.parses.0, after.parses.1 - before.parses.1),
    }
}

fn assert_doc_matches_whole(
    got: &super::super::Doc,
    meta: &super::super::Meta,
    src: &str,
    dialect: Dialect,
    streaming: bool,
    slot_key: Option<VerifiedSlotKey>,
) {
    let want = if streaming { parse_streaming_with(src, dialect) } else { parse_doc_with(src, dialect) };
    assert_eq!(*got.0, want.0, "blocks mismatch (streaming={streaming}, len={})", src.len());
    assert_eq!(&*got.1, &want.1[..], "sources mismatch");
    assert_eq!(&*got.2, &want.2[..], "tasks mismatch");
    assert_eq!(&*got.3, &want.4[..], "starts mismatch");
    assert_eq!(&*got.4, &want.5[..], "maps mismatch");
    assert_eq!(meta.len(), want.0.len());
    for (i, b) in want.0.iter().enumerate() {
        let fresh = precompute_block(b, want.5.get(i));
        assert_eq!(meta[i].digest, fresh.digest, "PreBlock digest mismatch at block {i}");
        assert_eq!(meta[i].flags, fresh.flags, "PreBlock flags mismatch at block {i}");
        assert_eq!(meta[i].dir, fresh.dir, "PreBlock dir mismatch at block {i}");
        assert_eq!(meta[i].links(), fresh.links(), "PreBlock links mismatch at block {i}");
    }
    if let Some(sk) = slot_key {
        let (ast_bytes, meta_bytes, cuts_match) = STREAMS.with_borrow(|c| {
            let entry = c.verified.peek(&sk).expect("verified slot must exist");
            (entry.parsed.ast_bytes, entry.parsed.meta_bytes, *entry.parsed.cuts == want.3)
        });
        let live_ast = bytes::doc_ast_bytes(&got.0, &got.4, &got.1);
        let live_meta: usize = meta.iter().map(|p| p.heap_bytes()).sum();
        assert_eq!(ast_bytes, live_ast, "ast_bytes accounting mismatch");
        assert_eq!(meta_bytes, live_meta, "meta_bytes accounting mismatch");
        assert!(cuts_match, "cuts mismatch");
    }
}

fn build_128kib_plain_reply() -> String {
    let mut s = String::with_capacity(140 * 1024);
    let mut i = 0usize;
    while s.len() < 128 * 1024 {
        match i % 4 {
            0 => s.push_str(&format!(
                "## Section {i}\n\nParagraph {i} explains how verified streaming avoids quadratic **prefix** scans and `String` copies across long replies.\n\n"
            )),
            1 => s.push_str(&format!(
                "- Bullet {i}.a with [inline link](https://example.com/{i}) and *emphasis*\n- Bullet {i}.b with `code_{i}` and plain prose\n\n"
            )),
            2 => s.push_str(&format!(
                "```rust\nfn step_{i}(n: usize) -> usize {{ n.saturating_add({i}) }}\n```\n\n"
            )),
            _ => s.push_str(&format!(
                "> Quoted summary {i}: keeping offsets, links, and selection bit-identical on every tick.\n\n"
            )),
        }
        i += 1;
    }
    s
}

fn build_table_and_nested_lists() -> String {
    let mut s = String::from(
        "# Metrics Table\n\n\
         | Row | Label | Code | Link | Notes |\n\
         | :--- | :---: | :--- | ---: | --- |\n",
    );
    for r in 0..200 {
        s.push_str(&format!(
            "| {r} | **Item {r}** | `val_{r}` | [ref](https://example.com/r/{r}) | Streaming row {r} detail |\n"
        ));
    }
    s.push_str("\n## Nested Lists\n\n");
    for i in 0..40 {
        s.push_str(&format!(
            "- Outer item {i}\n  - Child {i}.1 with **bold** and `code`\n    - Grandchild {i}.1.a\n    - Grandchild {i}.1.b\n"
        ));
    }
    s
}

fn next_chunk_end(s: &str, cur: usize, step: usize) -> usize {
    let mut end = (cur + step).min(s.len());
    while end < s.len() && !s.is_char_boundary(end) {
        end += 1;
    }
    end
}

#[test]
fn resolve_stream_state_machine_transitions() {
    let k = StreamSourceKey::new(7, 1, 100);
    assert_eq!(resolve_stream(None, k, 99), StreamResolution::InvalidProof);
    assert_eq!(resolve_stream(Some((1, 50)), k, 99), StreamResolution::InvalidProof);
    assert_eq!(resolve_stream(None, k, 100), StreamResolution::Miss);
    assert_eq!(resolve_stream(Some((1, 100)), k, 100), StreamResolution::ExactHit);
    assert_eq!(resolve_stream(Some((1, 64)), k, 100), StreamResolution::VerifiedAppend { prev_len: 64 });
    assert_eq!(resolve_stream(Some((1, 150)), k, 100), StreamResolution::ShorterPrefix);
    assert_eq!(resolve_stream(Some((2, 100)), k, 100), StreamResolution::EpochMismatch);
    assert_eq!(resolve_stream(Some((0, 64)), k, 100), StreamResolution::EpochMismatch);
}

#[test]
fn stream_128kib_plain_reply_eliminates_quadratic_prefix_scans_and_copies() {
    let full = build_128kib_plain_reply();
    assert!(full.len() >= 128 * 1024);
    let dialect = Dialect::default();
    let step = 128usize;

    // Verified append (copy_source = false) on a fresh cache: 0 prefix compares, 0 source copies,
    // and 0 hashed source bytes across all 1,025 chunks!
    STREAMS.with_borrow_mut(|c| {
        c.verified.clear();
        c.max_len = 0;
    });
    let sid_plain = 0xC42A_0001u64;
    let b_ver = snap_counters();
    let mut end = 0usize;
    let mut last_doc = None;
    let mut last_meta = None;
    while end < full.len() {
        end = next_chunk_end(&full, end, step);
        let key = StreamSourceKey::new(sid_plain, 1, end);
        let (doc, meta, _, snap) = stream_cached_verified(&full[..end], key, dialect, None, false);
        assert!(snap.is_none());
        last_doc = Some(doc);
        last_meta = Some(meta);
    }
    let ver = diff_counters(b_ver, snap_counters());

    assert_doc_matches_whole(
        last_doc.as_ref().unwrap(),
        last_meta.as_ref().unwrap(),
        &full,
        dialect,
        true,
        Some(VerifiedSlotKey { source_id: sid_plain, dialect, transform_id: None }),
    );

    // Exact-hit re-render on the hot verified slot costs 0 across every counter!
    let b_hit = snap_counters();
    let key_full = StreamSourceKey::new(sid_plain, 1, full.len());
    let _ = stream_cached_verified(&full, key_full, dialect, None, false);
    let hit = diff_counters(b_hit, snap_counters());
    assert_eq!(hit.prefix_compared, 0);
    assert_eq!(hit.source_copied, 0);
    assert_eq!(hit.hashed, 0);
    assert_eq!(hit.parses, (0, 0));

    // Verified append with copy_source backing enabled (need_copy_backing = true):
    // 0 prefix compares, O(N) amortized source copies (~256 KiB vs ~64 MiB)
    let sid_copy = 0xC42A_0002u64;
    let b_copy = snap_counters();
    let mut end = 0usize;
    let mut last_snap = None;
    while end < full.len() {
        end = next_chunk_end(&full, end, step);
        let key = StreamSourceKey::new(sid_copy, 1, end);
        let (_, _, _, snap) = stream_cached_verified(&full[..end], key, dialect, None, true);
        last_snap = snap;
    }
    let ver_copy = diff_counters(b_copy, snap_counters());
    let owner = super::super::CopySourceOwner::Epoch(last_snap.expect("copy_source snap"));
    owner.with_str(|s| assert_eq!(s, full));

    // Exact-hit re-render with copy_source backing enabled also costs 0 across every counter!
    let b_hit_copy = snap_counters();
    let key_copy_full = StreamSourceKey::new(sid_copy, 1, full.len());
    let (_, _, _, hit_snap) = stream_cached_verified(&full, key_copy_full, dialect, None, true);
    let hit_copy = diff_counters(b_hit_copy, snap_counters());
    assert_eq!(hit_copy.prefix_compared, 0);
    assert_eq!(hit_copy.source_copied, 0);
    assert_eq!(hit_copy.hashed, 0);
    assert_eq!(hit_copy.parses, (0, 0));
    super::super::CopySourceOwner::Epoch(hit_snap.expect("hit_snap")).with_str(|s| assert_eq!(s, full));

    // Baseline: legacy unkeyed stream_cached_with_meta
    let b_legacy = snap_counters();
    let mut end = 0usize;
    while end < full.len() {
        end = next_chunk_end(&full, end, step);
        let _ = stream_cached_with_meta(&full[..end], dialect);
    }
    let legacy = diff_counters(b_legacy, snap_counters());

    eprintln!(
        "[C4-2a 128KiB plain ({} B, {} B chunks)] legacy: prefix_cmp={} B, src_copy={} B, hash={} B | verified(no-copy): prefix_cmp={} B, src_copy={} B, hash={} B | verified(copy_source): prefix_cmp={} B, src_copy={} B, hash={} B",
        full.len(),
        step,
        legacy.prefix_compared,
        legacy.source_copied,
        legacy.hashed,
        ver.prefix_compared,
        ver.source_copied,
        ver.hashed,
        ver_copy.prefix_compared,
        ver_copy.source_copied,
        ver_copy.hashed,
    );

    assert!(
        legacy.prefix_compared > 5 * 1024 * 1024,
        "baseline must expose multi-MiB quadratic prefix compare: {}",
        legacy.prefix_compared
    );
    assert!(
        legacy.source_copied > 50 * 1024 * 1024,
        "baseline must expose ~64 MiB quadratic source copy: {}",
        legacy.source_copied
    );
    assert!(
        legacy.prefix_compared + legacy.hashed > 50 * 1024 * 1024,
        "baseline must expose ~64 MiB combined prefix compare + rehash: {} + {}",
        legacy.prefix_compared,
        legacy.hashed
    );
    assert_eq!(ver.prefix_compared, 0, "verified append must compare 0 prefix bytes");
    assert_eq!(ver.source_copied, 0, "verified append without copy_source must copy 0 source bytes");
    assert_eq!(ver.hashed, 0, "verified append must hash 0 source bytes");
    assert_eq!(ver_copy.prefix_compared, 0, "verified append with copy_source must compare 0 prefix bytes");
    assert_eq!(ver_copy.hashed, 0, "verified append with copy_source must hash 0 source bytes");
    assert!(
        legacy.source_copied >= ver_copy.source_copied.saturating_mul(50),
        "copy_source backing must reduce source copies by >= 50x: legacy={} vs verified_copy={}",
        legacy.source_copied,
        ver_copy.source_copied,
    );
}

#[test]
fn stream_200_row_table_and_nested_lists_128b_chunks_parity_and_linear_cost() {
    let full = build_table_and_nested_lists();
    let dialect = Dialect::default();
    let step = 128usize;

    STREAMS.with_borrow_mut(|c| {
        c.verified.clear();
        c.max_len = 0;
    });
    let sid = 0xC42A_0003u64;
    let b_ver = snap_counters();
    let mut end = 0usize;
    let mut last = None;
    while end < full.len() {
        end = next_chunk_end(&full, end, step);
        let key = StreamSourceKey::new(sid, 1, end);
        let (doc, meta, _, _) = stream_cached_verified(&full[..end], key, dialect, None, false);
        // Spot-check exact parity mid-table and mid-nested-list as well as at EOF.
        if end % (step * 32) == 0 || end == full.len() {
            assert_doc_matches_whole(
                &doc,
                &meta,
                &full[..end],
                dialect,
                true,
                Some(VerifiedSlotKey { source_id: sid, dialect, transform_id: None }),
            );
        }
        last = Some((doc, meta));
    }
    let ver = diff_counters(b_ver, snap_counters());

    let b_legacy = snap_counters();
    let mut end = 0usize;
    while end < full.len() {
        end = next_chunk_end(&full, end, step);
        let _ = stream_cached_with_meta(&full[..end], dialect);
    }
    let legacy = diff_counters(b_legacy, snap_counters());

    let (doc, meta) = last.unwrap();
    assert_doc_matches_whole(
        &doc,
        &meta,
        &full,
        dialect,
        true,
        Some(VerifiedSlotKey { source_id: sid, dialect, transform_id: None }),
    );
    // Verify the 200-row table actually parsed with all 200 rows.
    let table_rows = doc.0.iter().find_map(|b| match b {
        Block::Table(t) => Some(t.rows.len()),
        _ => None,
    });
    assert_eq!(table_rows, Some(200));

    eprintln!(
        "[C4-2a 200-row table + nested lists ({} B, {} B chunks)] legacy: prefix_cmp={} B, src_copy={} B | verified: prefix_cmp={} B, src_copy={} B, hash={} B, ref_scan={} B",
        full.len(),
        step,
        legacy.prefix_compared,
        legacy.source_copied,
        ver.prefix_compared,
        ver.source_copied,
        ver.hashed,
        ver.ref_def_scanned,
    );

    assert!(legacy.prefix_compared >= 1024 * 1024);
    assert!(legacy.source_copied >= 1024 * 1024);
    assert_eq!(ver.prefix_compared, 0);
    assert_eq!(ver.source_copied, 0);
    assert_eq!(ver.hashed, 0);
    assert!(
        ver.ref_def_scanned <= full.len().saturating_mul(2),
        "ref_def scan must stay linear: {} vs {}",
        ver.ref_def_scanned,
        full.len(),
    );
}

#[test]
fn same_length_middle_rewrite_with_bumped_epoch_forces_full_reparse() {
    let dialect = Dialect::default();
    let mut buf = AppendableSource::with_text(0xC42A_0010, "Header paragraph.\n\n");
    buf.append("Middle token: ALPHA_12345 in **bold**.\n\n");
    buf.append("Trailing paragraph stays the same.");

    let (doc1, meta1, _, snap1) = stream_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, true);
    assert_doc_matches_whole(&doc1, &meta1, buf.as_str(), dialect, true, None);
    let old_owner = super::super::CopySourceOwner::Epoch(snap1.expect("snap1"));
    let old_text = buf.as_str().to_owned();

    // Replace middle with an EXACT same-length different string; `replace` bumps `epoch`.
    let rewritten = old_text.replace("ALPHA_12345", "OMEGA_98765");
    assert_eq!(rewritten.len(), old_text.len());
    let prev_epoch = buf.epoch();
    buf.replace(rewritten.clone());
    assert_ne!(buf.epoch(), prev_epoch);

    let (doc2, meta2, _, snap2) = stream_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, true);
    assert_doc_matches_whole(
        &doc2,
        &meta2,
        buf.as_str(),
        dialect,
        true,
        Some(VerifiedSlotKey { source_id: buf.source_id(), dialect, transform_id: None }),
    );
    // Confirm the middle paragraph reflects OMEGA_98765, never stale ALPHA_12345.
    match &doc2.0[1] {
        Block::Para(inl) => {
            assert!(inl.text.contains("OMEGA_98765"), "must reflect rewritten middle: {:?}", inl.text);
            assert!(!inl.text.contains("ALPHA_12345"), "stale content leaked: {:?}", inl.text);
        }
        other => panic!("expected Para at block 1, got {other:?}"),
    }
    // Earlier frame's copy_source snapshot must remain immutable at old_text!
    old_owner.with_str(|s| assert_eq!(s, old_text));
    let new_owner = super::super::CopySourceOwner::Epoch(snap2.expect("snap2"));
    new_owner.with_str(|s| assert_eq!(s, rewritten));
}

#[test]
fn late_ref_def_after_64kib_resolves_earlier_link() {
    let dialect = Dialect::default();
    let mut buf = AppendableSource::with_text(0xC42A_0020, "See [foo] for details.\n\n");
    let _ = stream_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, false);

    // Stream > 64 KiB in 128-byte chunks with 0 prefix compares.
    let b = snap_counters();
    let mut n = 0usize;
    while buf.len() < 64 * 1024 {
        let chunk = format!("Paragraph {n:04}: ordinary streaming prose with `inline_{n}` and **weight**.\n\n");
        buf.append(&chunk);
        let _ = stream_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, false);
        n += 1;
    }
    let mid = diff_counters(b, snap_counters());
    assert_eq!(mid.prefix_compared, 0);
    assert_eq!(mid.source_copied, 0);

    // Now append the late reference definition `[foo]: https://example.com/late`.
    buf.append("[foo]: https://example.com/late\n");
    let (doc, meta, _, _) = stream_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, false);
    assert_doc_matches_whole(
        &doc,
        &meta,
        buf.as_str(),
        dialect,
        true,
        Some(VerifiedSlotKey { source_id: buf.source_id(), dialect, transform_id: None }),
    );
    match &doc.0[0] {
        Block::Para(inl) => {
            assert!(
                inl.links.iter().any(|(_, _, url)| url == "https://example.com/late"),
                "late reference definition must resolve earlier [foo] link: {:?}",
                inl.links,
            );
        }
        other => panic!("expected Para at block 0, got {other:?}"),
    }

    // Continuing to stream after the late ref-def stays bit-identical too.
    buf.append("\nMore text referencing [foo] again.");
    let (doc2, meta2, _, _) = stream_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, false);
    assert_doc_matches_whole(&doc2, &meta2, buf.as_str(), dialect, true, None);
}

#[test]
fn adaptive_reveal_shorter_prefix_and_interleaved_tabs_never_cross_contaminate() {
    let dialect = Dialect::default();
    let tab_a_full = "Tab A — 日本語 **bold** and `code_a`.\n\nSecond A paragraph with 🚀 emoji.\n\nThird A paragraph.";
    let tab_b_full = "Tab B — 한국어 *italic* and `code_b`.\n\nSecond B paragraph with 🎉 emoji.\n\nThird B paragraph.";
    let sid_a = 0xC42A_0030u64;
    let sid_b = 0xC42A_0031u64;

    // 1. Interleave Tab A and Tab B in lockstep.
    let b = snap_counters();
    let (mut ea, mut eb) = (0usize, 0usize);
    while ea < tab_a_full.len() || eb < tab_b_full.len() {
        if ea < tab_a_full.len() {
            ea = next_chunk_end(tab_a_full, ea, 16);
            let ka = StreamSourceKey::new(sid_a, 1, ea);
            let (da, ma, _, _) = stream_cached_verified(&tab_a_full[..ea], ka, dialect, None, false);
            assert_doc_matches_whole(&da, &ma, &tab_a_full[..ea], dialect, true, None);
        }
        if eb < tab_b_full.len() {
            eb = next_chunk_end(tab_b_full, eb, 16);
            let kb = StreamSourceKey::new(sid_b, 1, eb);
            let (db, mb, _, _) = stream_cached_verified(&tab_b_full[..eb], kb, dialect, None, false);
            assert_doc_matches_whole(&db, &mb, &tab_b_full[..eb], dialect, true, None);
        }
    }
    let inter = diff_counters(b, snap_counters());
    assert_eq!(inter.prefix_compared, 0);
    assert_eq!(inter.source_copied, 0);

    // 2. Adaptive-reveal shorter UTF-8 prefix on Tab A (`new_len < cached.len` on same epoch).
    let short_len = tab_a_full.floor_char_boundary(tab_a_full.len() / 3);
    let k_short = StreamSourceKey::new(sid_a, 1, short_len);
    let (d_short, m_short, _, _) = stream_cached_verified(&tab_a_full[..short_len], k_short, dialect, None, false);
    assert_doc_matches_whole(&d_short, &m_short, &tab_a_full[..short_len], dialect, true, None);

    // Advance again from short_len -> mid -> full and confirm verified append resumes cleanly.
    let mid_len = tab_a_full.floor_char_boundary((tab_a_full.len() * 2) / 3);
    let b_resume = snap_counters();
    let (d_mid, m_mid, _, _) =
        stream_cached_verified(&tab_a_full[..mid_len], StreamSourceKey::new(sid_a, 1, mid_len), dialect, None, false);
    let (d_full, m_full, _, _) =
        stream_cached_verified(tab_a_full, StreamSourceKey::new(sid_a, 1, tab_a_full.len()), dialect, None, false);
    let resume = diff_counters(b_resume, snap_counters());
    assert_eq!(resume.prefix_compared, 0);
    assert_eq!(resume.source_copied, 0);
    assert_doc_matches_whole(&d_mid, &m_mid, &tab_a_full[..mid_len], dialect, true, None);
    assert_doc_matches_whole(&d_full, &m_full, tab_a_full, dialect, true, None);

    // 3. Inconsistent InvalidProof (`key.len != src.len()`) falls back safely without corrupting Tab B.
    let bad_key = StreamSourceKey::new(sid_b, 1, tab_b_full.len() + 7);
    let (d_bad, m_bad, _, _) = stream_cached_verified(tab_b_full, bad_key, dialect, None, false);
    assert_doc_matches_whole(&d_bad, &m_bad, tab_b_full, dialect, true, None);
    // Tab B's verified slot at exact len is still intact.
    let (d_b_ok, m_b_ok, _, _) =
        stream_cached_verified(tab_b_full, StreamSourceKey::new(sid_b, 1, tab_b_full.len()), dialect, None, false);
    assert_doc_matches_whole(&d_b_ok, &m_b_ok, tab_b_full, dialect, true, None);
}

#[test]
fn streaming_newline_variants_copy_source_selection_and_input_transform() {
    let dialect = Dialect::default();

    // 1. Long single-paragraph stream WITHOUT any newlines.
    let mut no_nl = AppendableSource::new(0xC42A_0040);
    let b_nonl = snap_counters();
    for i in 0..80 {
        no_nl.append(&format!("word_{i} **bold_{i}** `code_{i}` "));
        let (doc, meta, _, _) = stream_cached_verified(no_nl.as_str(), no_nl.stream_key(), dialect, None, false);
        if i == 79 {
            assert_doc_matches_whole(&doc, &meta, no_nl.as_str(), dialect, true, None);
        }
    }
    let nonl_c = diff_counters(b_nonl, snap_counters());
    assert_eq!(nonl_c.prefix_compared, 0);
    assert_eq!(nonl_c.source_copied, 0);

    // 2. Non-streaming `doc_cached_verified` + `Markdown::from_shared(Arc<str>)` parity.
    let shared: Arc<str> = Arc::from("# Shared\n\nParagraph with [link](https://example.com) and `code`.");
    let (dd, dm, _, _) =
        doc_cached_verified(&shared, StreamSourceKey::new(0xC42A_0041, 1, shared.len()), dialect, None, false);
    assert_doc_matches_whole(&dd, &dm, &shared, dialect, false, None);

    // 3. Identity vs non-identity `InputTransform`.
    let id_xform = InputTransform::new(|_| Vec::new()).key(1u64);
    let mut id_buf = AppendableSource::with_text(0xC42A_0042, "Para one.\n\n");
    let _ = stream_cached_verified(id_buf.as_str(), id_buf.stream_key(), dialect, Some(&id_xform), false);
    let b_id = snap_counters();
    for i in 0..20 {
        id_buf.append(&format!("Para {i} streaming cleanly.\n\n"));
        let (doc, meta, _, _) =
            stream_cached_verified(id_buf.as_str(), id_buf.stream_key(), dialect, Some(&id_xform), false);
        assert_doc_matches_whole(&doc, &meta, id_buf.as_str(), dialect, true, None);
    }
    let id_c = diff_counters(b_id, snap_counters());
    assert_eq!(id_c.prefix_compared, 0);
    assert_eq!(id_c.source_copied, 0);

    // Non-identity transform: replaces `BLOCKED` with `ALLOWED` -> clean fallback to exact full parse.
    let edit_xform = InputTransform::new(|slice| {
        slice.match_indices("BLOCKED").map(|(at, m)| InputEdit::new(at..at + m.len(), "ALLOWED")).collect()
    })
    .key(2u64);
    let mut ed_buf = AppendableSource::with_text(0xC42A_0043, "First paragraph.\n\n");
    let _ = stream_cached_verified(ed_buf.as_str(), ed_buf.stream_key(), dialect, Some(&edit_xform), false);
    ed_buf.append("Second with BLOCKED token.\n\n");
    let (ed_doc, ed_meta, _, _) =
        stream_cached_verified(ed_buf.as_str(), ed_buf.stream_key(), dialect, Some(&edit_xform), false);
    let (ref_doc, ref_meta, _) = stream_cached_with_transform(ed_buf.as_str(), dialect, Some(&edit_xform));
    assert_eq!(*ed_doc.0, *ref_doc.0, "non-identity InputTransform blocks must match exact reference");
    assert_eq!(*ed_doc.4, *ref_doc.4, "non-identity InputTransform maps must match exact reference");
    assert_eq!(ed_meta.len(), ref_meta.len());
    // Follow-up append after an edited parse continues matching exact reference.
    ed_buf.append("Third with another BLOCKED item.");
    let (ed_doc2, _, _, _) =
        stream_cached_verified(ed_buf.as_str(), ed_buf.stream_key(), dialect, Some(&edit_xform), false);
    let (ref_doc2, _, _) = stream_cached_with_transform(ed_buf.as_str(), dialect, Some(&edit_xform));
    assert_eq!(*ed_doc2.0, *ref_doc2.0);
    assert_eq!(*ed_doc2.4, *ref_doc2.4);

    // 4. End-to-end `Runtime` selection & `copy_source` test using `Markdown::for_stream` + `render_str`
    //    and `Markdown::from_shared`.
    struct App {
        buf: AppendableSource,
        style: MarkdownStyle,
        use_shared: bool,
    }
    let mut rt = Runtime::new(
        App {
            buf: AppendableSource::with_text(0xC42A_0044, "# Title\n\nFirst **bold** line.\n\n- item 1\n- item 2"),
            style: MarkdownStyle::neutral(true),
            use_shared: false,
        },
        |s: &App, _| {
            let md = if s.use_shared {
                let shared: Arc<str> = Arc::from(s.buf.as_str());
                Markdown::from_shared(shared)
                    .streaming(true)
                    .stream_key(s.buf.stream_key())
                    .selectable(true)
                    .copy_source(true)
                    .render(&s.style)
            } else {
                Markdown::for_stream(s.buf.stream_key())
                    .selectable(true)
                    .copy_source(true)
                    .render_str(&s.style, s.buf.as_str())
            };
            col().w(480.0).child(md.key("md"))
        },
        (480.0, 400.0),
        Env::default(),
    );
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.0);

    let copy_all = |rt: &mut Runtime<App>, clipboard: &rune::clipboard::MemoryClipboard| -> String {
        rt.update(|_, tx| tx.select_all_text("md"));
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
        rt.frame(2.0 / 60.0);
        clipboard.text().map(|t| t.to_string()).unwrap_or_default()
    };

    let expected_1 = rt.state.buf.as_str().to_owned();
    assert_eq!(copy_all(&mut rt, &clipboard).trim_end(), expected_1.trim_end());

    // Append more blocks (table + paragraph) via `AppendableSource::append` (0 prefix compares).
    let b_rt = snap_counters();
    rt.update(|s, _| {
        s.buf.append("\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\nTail [link](https://example.com).");
    });
    rt.frame(1.0 / 60.0);
    let rt_c = diff_counters(b_rt, snap_counters());
    assert_eq!(rt_c.prefix_compared, 0);
    let expected_2 = rt.state.buf.as_str().to_owned();
    assert_eq!(copy_all(&mut rt, &clipboard).trim_end(), expected_2.trim_end());

    // Rewrite with bumped epoch -> copy_source reflects rewritten text.
    rt.update(|s, _| s.buf.replace("# Rewritten\n\nFresh content only."));
    rt.frame(1.0 / 60.0);
    assert_eq!(copy_all(&mut rt, &clipboard).trim_end(), "# Rewritten\n\nFresh content only.");

    // Switch to `Markdown::from_shared` path and verify identical copy_source.
    rt.update(|s, _| s.use_shared = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(copy_all(&mut rt, &clipboard).trim_end(), "# Rewritten\n\nFresh content only.");
}

#[test]
fn verified_cache_bounds_active_rest_eviction_and_exact_gauge_accounting() {
    let mut rt = Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), Env::default());
    let mut commit = || {
        rt.invalidate();
        rt.frame(0.01);
    };
    commit();

    let dialect = Dialect::default();
    let make_entry = |src: &str, epoch: u64| -> VerifiedEntry {
        let parsed =
            super::super::parse_full(src, crate::markdown::stream::parse_streaming_with_refs, true, dialect, None, true);
        VerifiedEntry { epoch, len: src.len(), parsed, backing: None }
    };

    // 1. Hard count cap (`<= MAX_VERIFIED_ENTRIES`) even when inserting 32 distinct streams.
    let mut cache = VerifiedCache::new(MAX_VERIFIED_ENTRIES, 4 << 20);
    for i in 0..32u64 {
        let s = format!("# Stream {i}\n\nParagraph {i} with **bold** text.");
        let sk = VerifiedSlotKey { source_id: i + 1, dialect, transform_id: None };
        let entry = make_entry(&s, 1);
        let expected_entry_bytes = bytes::verified_entry_heap_bytes(&entry);
        cache.insert(sk, entry);
        assert!(cache.len() <= MAX_VERIFIED_ENTRIES, "count cap exceeded: {}", cache.len());
        assert_eq!(cache.bytes(), cache.gauge_bytes(), "gauge must match tracked bytes");
        if i == 0 {
            assert_eq!(cache.bytes(), expected_entry_bytes);
        }
    }
    assert_eq!(cache.len(), MAX_VERIFIED_ENTRIES);

    // 2. Hard byte ceiling eviction on a tight 16 KiB budget.
    let mut tight = VerifiedCache::new(16, 16 * 1024);
    for i in 0..8u64 {
        commit();
        let s: String = (0..40).map(|j| format!("stream {i} para {j} **bold** `code`\n\n")).collect();
        let sk = VerifiedSlotKey { source_id: 100 + i, dialect, transform_id: None };
        tight.insert(sk, make_entry(&s, 1));
        assert_eq!(tight.bytes(), tight.gauge_bytes());
    }
    assert!(tight.bytes() <= 16 * 1024 + 64 * 1024, "tight budget must evict cold entries: {}", tight.bytes(),);
    assert!(tight.len() < 8, "tight budget must evict older streams: {}", tight.len());

    // 3. `touch_hit` attaching `copy_source` backing updates exact byte accounting, enforces
    //    `max_bytes` eviction on growth, and keeps `gauge_bytes()` exact.
    let sample: String = (0..64).map(|i| format!("Line {i}: hello **world** with copy_source backing.\n\n")).collect();
    let e_a = make_entry(&sample, 1);
    let e_b = make_entry(&sample, 1);
    let base_entry_bytes = bytes::verified_entry_heap_bytes(&e_a);
    let cap_for_two = base_entry_bytes * 2 + 128;
    let mut single = VerifiedCache::new(4, cap_for_two);
    let sk_cold = VerifiedSlotKey { source_id: 776, dialect, transform_id: None };
    let sk = VerifiedSlotKey { source_id: 777, dialect, transform_id: None };
    single.insert(sk_cold, e_a);
    single.insert(sk, e_b);
    assert_eq!(single.len(), 2);
    let hit = single.touch_hit(&sk, &sample, true);
    assert!(hit.is_some());
    assert_eq!(single.len(), 1, "lazy EpochBacking growth past max_bytes must evict cold sibling");
    assert!(single.peek(&sk).is_some(), "touched entry must stay cached");
    assert!(single.peek(&sk_cold).is_none(), "cold sibling must be evicted");
    assert_eq!(single.bytes(), single.gauge_bytes());
    let expected_after = bytes::verified_entry_heap_bytes(single.peek(&sk).unwrap());
    assert_eq!(single.bytes(), expected_after);

    // 4. `rest()` evicts entries not drawn in the live runtime's last commit and zeroes gauge.
    commit();
    commit();
    single.rest();
    assert_eq!(single.len(), 0);
    assert_eq!(single.bytes(), 0);
    assert_eq!(single.gauge_bytes(), 0);
}

#[test]
fn verified_cache_rest_and_trim_shrink_buffer_slack_while_keeping_active_entries() {
    use std::rc::Rc;

    use super::super::source::{CopySourceOwner, CopySourceSnap, EpochBacking};

    let mut rt = Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), Env::default());
    let mut commit = || {
        rt.invalidate();
        rt.frame(0.01);
    };
    commit();

    let dialect = Dialect::default();
    let mut cache = VerifiedCache::new(MAX_VERIFIED_ENTRIES, 4 << 20);

    // Seed 15 cold streams (above `hash_usable_cap`'s 14-slot floor, leaving room for 1 live
    // stream inside `MAX_VERIFIED_ENTRIES = 16`) so the table expands to 32 buckets before rest.
    for i in 0..15u64 {
        let s = format!("# Cold {i}\n\nParagraph {i}.");
        let parsed =
            super::super::parse_full(&s, crate::markdown::stream::parse_streaming_with_refs, true, dialect, None, true);
        let sk = VerifiedSlotKey { source_id: 1000 + i, dialect, transform_id: None };
        cache.insert(sk, VerifiedEntry { epoch: 1, len: s.len(), parsed, backing: None });
    }
    let cap_before = cache.capacity();

    // Advance commit so the 15 cold streams are no longer live, then insert 1 live stream with
    // deliberate spare Vec + EpochBacking capacity (simulating geometric streaming growth).
    commit();
    let live_src = "# Active Stream\n\nStill visible at rest.";
    let mut parsed =
        super::super::parse_full(live_src, crate::markdown::stream::parse_streaming_with_refs, true, dialect, None, true);
    Rc::get_mut(&mut parsed.doc.0).unwrap().reserve(512);
    Rc::get_mut(&mut parsed.doc.4).unwrap().reserve(512);
    Rc::get_mut(&mut parsed.meta).unwrap().reserve(512);
    let blocks_cap_before = parsed.doc.0.capacity();
    let maps_cap_before = parsed.doc.4.capacity();
    let meta_cap_before = parsed.meta.capacity();
    let backing = EpochBacking::from_str(live_src);
    backing.borrow_mut().buf.reserve(4096);
    let backing_cap_before = backing.borrow().buf.capacity();
    let snap = CopySourceSnap::new(&backing, live_src.len());
    let live_sk = VerifiedSlotKey { source_id: 2000, dialect, transform_id: None };
    let live_entry_init = VerifiedEntry { epoch: 1, len: live_src.len(), parsed, backing: Some(backing) };
    let live_bytes_before = bytes::verified_entry_heap_bytes(&live_entry_init);
    cache.insert(live_sk, live_entry_init);
    assert_eq!(cache.bytes(), cache.gauge_bytes());

    // `rest()` drops the 15 cold streams, shrinks the map AND the surviving entry's own vector
    // and backing capacities, preserves `CopySourceSnap`, and keeps byte + gauge accounting exact.
    cache.rest();
    assert_eq!(cache.len(), 1, "active entry must stay warm on rest()");
    assert!(cache.capacity() < cap_before, "sparse map must shrink on rest(): {} < {cap_before}", cache.capacity());
    let live_entry = cache.peek(&live_sk).expect("active entry present");
    assert!(live_entry.parsed.doc.0.capacity() < blocks_cap_before, "surviving blocks Vec must shrink on rest()");
    assert!(live_entry.parsed.doc.4.capacity() < maps_cap_before, "surviving maps Vec must shrink on rest()");
    assert!(live_entry.parsed.meta.capacity() < meta_cap_before, "surviving meta Vec must shrink on rest()");
    assert!(
        live_entry.backing.as_ref().unwrap().borrow().buf.capacity() < backing_cap_before,
        "surviving EpochBacking must shrink on rest()",
    );
    assert!(
        cache.bytes() < live_bytes_before,
        "surviving entry bytes must shrink on rest(): {} < {live_bytes_before}",
        cache.bytes(),
    );
    assert_eq!(cache.bytes(), bytes::verified_entry_heap_bytes(live_entry));
    assert_eq!(cache.bytes(), cache.gauge_bytes());
    assert_eq!(CopySourceOwner::Epoch(snap).with_str(ToOwned::to_owned), live_src);

    // `trim_unused()` leaves actively-touched streams untouched, then trims slack once quiet for
    // `SWEEP_INTERVAL` commits while keeping the entry warm and gauge accounting exact.
    let quiet_src = "# Quiet Stream\n\nFinished streaming but still within TTL.";
    let mut q_parsed =
        super::super::parse_full(quiet_src, crate::markdown::stream::parse_streaming_with_refs, true, dialect, None, true);
    Rc::get_mut(&mut q_parsed.doc.0).unwrap().reserve(512);
    Rc::get_mut(&mut q_parsed.doc.4).unwrap().reserve(512);
    Rc::get_mut(&mut q_parsed.meta).unwrap().reserve(512);
    let q_blocks_cap = q_parsed.doc.0.capacity();
    let q_maps_cap = q_parsed.doc.4.capacity();
    let q_meta_cap = q_parsed.meta.capacity();
    let q_backing = EpochBacking::from_str(quiet_src);
    q_backing.borrow_mut().buf.reserve(4096);
    let q_backing_cap = q_backing.borrow().buf.capacity();
    let quiet_sk = VerifiedSlotKey { source_id: 2001, dialect, transform_id: None };
    cache
        .insert(quiet_sk, VerifiedEntry { epoch: 1, len: quiet_src.len(), parsed: q_parsed, backing: Some(q_backing) });
    let bytes_before_trim = cache.bytes();

    // Same commit: active entry keeps its spare capacity for in-place streaming growth.
    cache.trim_unused();
    let active_q = cache.peek(&quiet_sk).expect("active quiet entry present");
    assert_eq!(active_q.parsed.doc.0.capacity(), q_blocks_cap);
    assert_eq!(active_q.backing.as_ref().unwrap().borrow().buf.capacity(), q_backing_cap);

    // Advance `SWEEP_INTERVAL` commits so the entry is quiet (still well below `STALE_COMMITS`).
    for _ in 0..super::SWEEP_INTERVAL {
        commit();
    }
    cache.trim_unused();
    let trimmed_q = cache.peek(&quiet_sk).expect("quiet entry must stay warm on trim_unused()");
    assert!(trimmed_q.parsed.doc.0.capacity() < q_blocks_cap, "quiet blocks Vec must shrink on trim_unused()");
    assert!(trimmed_q.parsed.doc.4.capacity() < q_maps_cap, "quiet maps Vec must shrink on trim_unused()");
    assert!(trimmed_q.parsed.meta.capacity() < q_meta_cap, "quiet meta Vec must shrink on trim_unused()");
    assert!(
        trimmed_q.backing.as_ref().unwrap().borrow().buf.capacity() < q_backing_cap,
        "quiet EpochBacking must shrink on trim_unused()",
    );
    assert!(cache.bytes() < bytes_before_trim, "quiet entry bytes must drop on trim_unused()");
    assert_eq!(cache.bytes(), cache.gauge_bytes());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn verified_cache_wall_clock_trim_evicts_abandoned_trims_quiet_slack_and_protects_live_siblings() {
    use std::rc::Rc;
    use std::time::Duration;

    use super::super::source::{CopySourceOwner, CopySourceSnap, EpochBacking};

    std::thread::spawn(|| {
        let mut rt_a = Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), Env::default());
        let mut rt_b = Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), Env::default());
        let dialect = Dialect::default();
        let make_entry = |src: &str, reserve: usize| -> (VerifiedEntry, Option<CopySourceSnap>) {
            let mut parsed =
                super::super::parse_full(src, crate::markdown::stream::parse_streaming_with_refs, true, dialect, None, true);
            let (backing, snap) = if reserve > 0 {
                Rc::get_mut(&mut parsed.doc.0).unwrap().reserve(reserve);
                Rc::get_mut(&mut parsed.meta).unwrap().reserve(reserve);
                let b = EpochBacking::from_str(src);
                b.borrow_mut().buf.reserve(reserve * 8);
                let s = CopySourceSnap::new(&b, src.len());
                (Some(b), Some(s))
            } else {
                (None, None)
            };
            (VerifiedEntry { epoch: 1, len: src.len(), parsed, backing }, snap)
        };

        let mut cache = VerifiedCache::new(MAX_VERIFIED_ENTRIES, 4 << 20);
        let before_insert = rune::time::now();

        // Commit 1 on A: abandoned stream.
        rt_a.invalidate();
        rt_a.frame(0.01);
        let abandoned_sk = VerifiedSlotKey { source_id: 3001, dialect, transform_id: None };
        cache.insert(abandoned_sk, make_entry("# Abandoned\n\nOld tab.", 0).0);

        // Commit on B: sibling window's static stream.
        rt_b.invalidate();
        rt_b.frame(0.01);
        let sibling_sk = VerifiedSlotKey { source_id: 3002, dialect, transform_id: None };
        let sibling_src = "# Sibling\n\nPinned by window B.";
        cache.insert(sibling_sk, make_entry(sibling_src, 0).0);

        // Commit 2 on A: A touches sibling (setting prev_live) then moves to a new active stream
        // with spare Vec + EpochBacking capacity and enters a loop-only animation (0 further commits).
        rt_a.invalidate();
        rt_a.frame(0.01);
        assert!(cache.touch_hit(&sibling_sk, sibling_src, false).is_some());
        rt_a.invalidate();
        rt_a.frame(0.01);
        let active_sk = VerifiedSlotKey { source_id: 3003, dialect, transform_id: None };
        let active_src = "# Active\n\nStill visible during spinner animation.";
        let (active_entry, active_snap) = make_entry(active_src, 512);
        let active_blocks_cap = active_entry.parsed.doc.0.capacity();
        let active_backing_cap = active_entry.backing.as_ref().unwrap().borrow().buf.capacity();
        cache.insert(active_sk, active_entry);
        let after_insert = rune::time::now();

        // Before 15 s: abandoned stays warm and active keeps its spare streaming slack.
        cache.trim_unused_at(before_insert + Duration::from_secs(14));
        assert!(cache.peek(&abandoned_sk).is_some());
        assert!(cache.peek(&sibling_sk).is_some());
        assert_eq!(cache.peek(&active_sk).unwrap().parsed.doc.0.capacity(), active_blocks_cap);
        assert_eq!(cache.bytes(), cache.gauge_bytes());

        // At >= 15 s with zero commit delta: abandoned evicts, sibling survives via prev_live,
        // and active survives while trimming its spare Vec/EpochBacking slack cleanly.
        cache.trim_unused_at(after_insert + crate::budget::STALE_WALL_AGE);
        assert!(cache.peek(&abandoned_sk).is_none(), "abandoned stream must evict at 15 s wall age");
        assert!(cache.peek(&sibling_sk).is_some(), "sibling live commit must survive wall-clock trim");
        let active = cache.peek(&active_sk).expect("current commit stream must survive wall-clock trim");
        assert!(active.parsed.doc.0.capacity() < active_blocks_cap, "quiet active blocks Vec must trim at 15 s");
        assert!(
            active.backing.as_ref().unwrap().borrow().buf.capacity() < active_backing_cap,
            "quiet active EpochBacking must trim at 15 s"
        );
        assert_eq!(cache.bytes(), cache.gauge_bytes());
        assert_eq!(CopySourceOwner::Epoch(active_snap.unwrap()).with_str(ToOwned::to_owned), active_src);

        // Once B advances to a new commit without touching sibling_sk, wall-clock trim reclaims it.
        rt_b.invalidate();
        rt_b.frame(0.01);
        cache.trim_unused_at(after_insert + crate::budget::STALE_WALL_AGE + Duration::from_secs(5));
        assert!(cache.peek(&sibling_sk).is_none(), "sibling stream must evict once window B moves on");
        assert!(cache.peek(&active_sk).is_some(), "window A's live stream stays cached");
        assert_eq!(cache.bytes(), cache.gauge_bytes());
    })
    .join()
    .unwrap();
}

#[test]
fn doc_cached_verified_populates_chunks_and_skips_trailing_block() {
    let dialect = Dialect::default();
    let make_paras = |range: std::ops::Range<usize>, tag: &str| -> String {
        range.map(|i| format!("{tag}{i:04} paragraph body.\n\n")).collect()
    };

    // 1. Small documents (<= LEAF_SIZE) leave `ChunkIndex` empty without allocating.
    let small = make_paras(0..5, "VSmall");
    let (_, _, small_chunks, _) =
        doc_cached_verified(&small, StreamSourceKey::new(0xC42A_0090, 1, small.len()), dialect, None, false);
    assert!(small_chunks.leaves().is_empty());

    // 2. 33 blocks -> 1 settled leaf (0..32); verified append to 65 -> 2 leaves, zero prefix compare/copy.
    let mut buf = AppendableSource::with_text(0xC42A_0091, &make_paras(0..33, "VChunk"));
    let (doc1, meta1, chunks1, _) = doc_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, false);
    assert_eq!(doc1.0.len(), 33);
    assert_eq!(chunks1.leaves().len(), 1);
    assert_doc_matches_whole(&doc1, &meta1, buf.as_str(), dialect, false, None);

    let before = snap_counters();
    buf.append(&make_paras(33..65, "VChunk"));
    let (doc2, meta2, chunks2, _) = doc_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, false);
    let counts = diff_counters(before, snap_counters());
    assert_eq!(counts.prefix_compared, 0);
    assert_eq!(counts.source_copied, 0);
    assert_eq!(doc2.0.len(), 65);
    assert_eq!(chunks2.leaves().len(), 2);
    assert_doc_matches_whole(&doc2, &meta2, buf.as_str(), dialect, false, None);

    // Late reference definition falls back to full parse and resyncs chunks cleanly.
    buf.append("[late-ref]: https://verified-chunks.example.test\n");
    let (doc3, meta3, chunks3, _) = doc_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, false);
    assert_eq!(chunks3.leaves().len(), 2);
    assert_doc_matches_whole(&doc3, &meta3, buf.as_str(), dialect, false, None);

    // 3. Unclosed trailing code fence stays outside settled leaves and matches `parse_doc_with`.
    let mut unclosed = make_paras(0..32, "VOpen");
    unclosed.push_str("```rust\nfn unclosed_tail() {\n");
    let (ud, um, uc, _) =
        doc_cached_verified(&unclosed, StreamSourceKey::new(0xC42A_0092, 1, unclosed.len()), dialect, None, false);
    assert_eq!(ud.0.len(), 33);
    assert_eq!(uc.leaves().len(), 1);
    assert_doc_matches_whole(&ud, &um, &unclosed, dialect, false, None);

    // 4. Adopting an unkeyed `CACHE.docs` hit populates chunks on the verified copy without mutating `CACHE.docs`.
    let warm = make_paras(0..35, "VWarm");
    assert_eq!(crate::markdown::parse_cached(&warm).len(), 35);
    let (wd, wm, wc, _) =
        doc_cached_verified(&warm, StreamSourceKey::new(0xC42A_0093, 1, warm.len()), dialect, None, false);
    assert_eq!(wc.leaves().len(), 1);
    assert_doc_matches_whole(&wd, &wm, &warm, dialect, false, None);
    CACHE.with_borrow(|c| {
        assert!(c.peek(&warm, dialect).expect("warm docs entry").chunks.leaves().is_empty());
    });
}
