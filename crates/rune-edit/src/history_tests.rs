use super::*;

#[test]
fn a_group_opened_on_a_secure_field_records_from_when_it_turns_plain() {
    let mut e = TextEdit::new("pw").secure();
    e.undo_group(|e| {
        e.insert("1");
        assert!(matches!(e.group, Group::Unrecorded));
        e.set_secure(false);
        e.insert("a");
        e.set_secure(false);
        e.insert("b");
    });
    assert_eq!(e.text, "pw1ab");
    e.undo();
    assert_eq!(e.text, "pw1", "one step, from when the field turned plain, not moved by a second set_secure(false)");
    e.undo();
    assert_eq!(e.text, "pw1");
}

#[test]
fn a_group_is_closed_in_clones_and_holds_undo_until_it_closes() {
    let mut e = TextEdit::new("a");
    e.undo_group(|e| {
        e.insert("b");
        assert!(e.group.is_open() && !e.clone().group.is_open());
        e.undo();
        assert_eq!(e.text, "ab", "undo waits for the group to close");
        e.set_secure(true);
        assert!(matches!(e.group, Group::Unrecorded), "turning secure drops the baseline's text");
        e.set_secure(false);
        e.replace_text("c");
    });
    assert!(!e.group.is_open());
    e.undo();
    assert_eq!(e.text, "c", "replace_text in the group discards the history before it");
}

#[cfg(feature = "json")]
#[test]
fn a_stored_soft_break_past_u32_is_rejected_not_wrapped() {
    // A stored line index wider than the `u32` the model keeps must not wrap into a real line.
    let mut e = TextEdit::new("a\nb");
    e.set_caret(2);
    e.insert("c");
    let mut v = e.history_json(8, 1 << 20).expect("history json");
    let after = v["undo"].as_array_mut().unwrap().last_mut().unwrap()["a"].as_object_mut().unwrap();
    after.insert("s".into(), serde_json::json!([u64::from(u32::MAX) + 2]));

    // A document one keystroke ahead of the stored one, so the history would be taken.
    let mut target = TextEdit::new("a\ncb");
    target.set_caret(4);
    target.insert("d");
    assert!(!target.restore_history_json(&v), "a soft break of 2^32+1 is not line 1");
    assert_eq!(target.text, "a\ncbd");
}

#[cfg(feature = "json")]
#[test]
fn a_stored_step_at_the_end_of_memory_is_rejected_not_overflowed() {
    // `"at": u64::MAX` fits `usize` on a 64-bit build; adding the inserted text's length to it
    // must not overflow.
    let mut e = TextEdit::new("a");
    e.set_caret(1);
    e.insert("b");
    let mut v = e.history_json(8, 1 << 20).expect("history json");
    let step = v["undo"].as_array_mut().unwrap().last_mut().unwrap().as_object_mut().unwrap();
    step.insert("at".into(), serde_json::json!(u64::MAX));
    step.insert("i".into(), serde_json::json!("x"));

    let mut target = TextEdit::new("ab");
    target.set_caret(2);
    target.insert("c");
    assert!(!target.restore_history_json(&v));
    assert_eq!(target.text, "abc");
}

fn key_text(s: &str) -> KeyEvent {
    KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }
}

fn key_enter(shift: bool) -> KeyEvent {
    KeyEvent { key: Key::Enter, mods: Mods { shift, ..Mods::default() } }
}

fn key_plain(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn hash_edit(e: &TextEdit) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    e.hash(&mut h);
    h.finish()
}

#[test]
fn plain_blocks_stay_sparse_and_preserve_equality_hash_and_cache_semantics() {
    // Plain documents keep zero runs and do not populate the dense slice cache for <= 1024 lines.
    let small = TextEdit::new("a\nb\nc");
    assert!(small.blocks.is_empty());
    assert!(!small.blocks.has_cache());
    assert_eq!(small.blocks(), &[Block::Paragraph; 3]);
    assert!(!small.blocks.has_cache(), "small plain blocks() borrows static slice without caching");

    // Toggling a heading on and back off collapses back to empty sparse storage.
    let mut toggled = TextEdit::new("a\nb\nc");
    toggled.set_caret(0);
    toggled.set_block(Block::Heading(2));
    assert_eq!(toggled.blocks.runs().len(), 1);
    assert_eq!(toggled.blocks(), &[Block::Heading(2), Block::Paragraph, Block::Paragraph]);
    toggled.set_block(Block::Paragraph);
    assert!(toggled.blocks.is_empty(), "all-Paragraph resets to sparse empty");
    toggled.set_caret(toggled.text.len());
    toggled.clear_history();
    assert_eq!(toggled, small);
    assert_eq!(hash_edit(&toggled), hash_edit(&small));

    // Default and TextEdit::new("") share identical canonical representation and hash.
    let def = TextEdit::default();
    let empty = TextEdit::new("");
    assert_eq!(def, empty);
    assert_eq!(hash_edit(&def), hash_edit(&empty));
    assert_eq!(def.blocks(), &[Block::Paragraph]);

    // Secure multi-line fields stay sparse and return a single Paragraph slice.
    let sec = TextEdit::new("line1\nline2\nline3").secure();
    assert!(sec.blocks.is_empty());
    assert_eq!(sec.blocks(), &[Block::Paragraph]);
    assert!(!sec.blocks.has_cache());
}

#[test]
fn sparse_blocks_rle_merges_splits_and_handles_large_code_block() {
    let lines = 10_000usize;
    let text = "x\n".repeat(lines - 1) + "x";
    let mut e = TextEdit::from_parts(text, vec![], vec![Block::Code; lines]);
    assert_eq!(e.blocks.runs().len(), 1, "10k contiguous Code lines collapse to 1 run");
    assert_eq!(e.blocks.runs()[0].start, 0);
    assert_eq!(e.blocks.runs()[0].end, lines as u32);

    // Splitting line 0 inside a code block extends the single run in O(1).
    e.set_caret(1);
    e.key(&key_enter(false), None);
    assert_eq!(e.blocks.runs().len(), 1);
    assert_eq!(e.blocks.runs()[0].end, (lines + 1) as u32);

    // Resetting a middle line splits into 2 runs; setting it back merges back into 1 run.
    let mid_byte = 2 * 5_000;
    e.set_caret(mid_byte);
    e.set_block(Block::Paragraph);
    assert_eq!(e.blocks.runs().len(), 2);
    assert_eq!(e.active_block(), Block::Paragraph);
    e.set_block(Block::Code);
    assert_eq!(e.blocks.runs().len(), 1);

    // Undo restores the split, then the original 10k-line run.
    e.undo();
    assert_eq!(e.blocks.runs().len(), 2);
    e.undo();
    assert_eq!(e.blocks.runs().len(), 1);
    assert_eq!(e.blocks.runs()[0].end, (lines + 1) as u32);
    e.undo();
    assert_eq!(e.blocks.runs()[0].end, lines as u32);
}

#[test]
fn undo_redo_round_trips_with_mixed_plain_and_styled_blocks() {
    let mut e = TextEdit::from_parts(
        "title\nbody\nitem1\nitem2\nquote\ncode\ntail",
        vec![
            MarkRange { start: 6, end: 10, mark: Mark::Bold },
            MarkRange { start: 23, end: 28, mark: Mark::Italic },
        ],
        vec![
            Block::Heading(1),
            Block::Paragraph,
            Block::Bullet(0),
            Block::Bullet(1),
            Block::Quote,
            Block::Code,
            Block::Paragraph,
        ],
    );
    let mut states = Vec::new();
    let capture = |ed: &TextEdit| {
        (
            ed.text.clone(),
            ed.marks().to_vec(),
            ed.blocks().to_vec(),
            ed.soft_breaks().to_vec(),
        )
    };
    let mut step_carets = Vec::new();
    states.push(capture(&e));

    // Step 1: insert bold text inside body paragraph.
    e.set_caret(10);
    let c0 = (e.anchor, e.focus);
    e.key(&key_text("!"), None);
    step_carets.push((c0, (e.anchor, e.focus)));
    states.push(capture(&e));

    // Step 2: indent bullet item1.
    e.break_history_group();
    let item1_pos = e.text.find("item1").unwrap();
    e.set_caret(item1_pos);
    let c0 = (e.anchor, e.focus);
    assert!(e.indent_list());
    step_carets.push((c0, (e.anchor, e.focus)));
    states.push(capture(&e));

    // Step 3: insert soft break inside quote.
    let quote_mid = e.text.find("ote").unwrap();
    e.set_caret(quote_mid);
    let c0 = (e.anchor, e.focus);
    e.key(&key_enter(true), None);
    step_carets.push((c0, (e.anchor, e.focus)));
    states.push(capture(&e));

    // Step 4: insert horizontal rule at end of tail.
    e.break_history_group();
    e.set_caret(e.text.len());
    let c0 = (e.anchor, e.focus);
    e.insert_rule();
    step_carets.push((c0, (e.anchor, e.focus)));
    states.push(capture(&e));

    // Step 5: toggle heading back to paragraph.
    e.set_caret(0);
    let c0 = (e.anchor, e.focus);
    e.toggle_block(Block::Heading(1));
    step_carets.push((c0, (e.anchor, e.focus)));
    states.push(capture(&e));

    // Step 6: type on plain tail line.
    e.set_caret(e.text.len());
    let c0 = (e.anchor, e.focus);
    e.key(&key_text("end"), None);
    step_carets.push((c0, (e.anchor, e.focus)));
    states.push(capture(&e));

    assert_eq!(e.history_len(), (step_carets.len(), 0));

    // Walk all the way back with undo and verify exact text, attrs, and pre-edit caret.
    for i in (0..step_carets.len()).rev() {
        e.undo();
        assert_eq!(capture(&e), states[i]);
        assert_eq!((e.anchor, e.focus), step_carets[i].0);
    }
    assert_eq!(e.history_len(), (0, step_carets.len()));

    // Walk all the way forward with redo and verify exact text, attrs, and post-edit caret.
    for i in 0..step_carets.len() {
        e.redo();
        assert_eq!(capture(&e), states[i + 1]);
        assert_eq!((e.anchor, e.focus), step_carets[i].1);
    }
    assert_eq!(e.history_len(), (step_carets.len(), 0));
}

#[test]
fn insert_delete_split_merge_lines_across_paragraph_boundaries() {
    let mut e = TextEdit::from_parts(
        "\nheading\npara\nbullet\n\ncode\nafter",
        vec![MarkRange { start: 9, end: 13, mark: Mark::Underline }],
        vec![
            Block::Paragraph,
            Block::Heading(2),
            Block::Paragraph,
            Block::Bullet(0),
            Block::Paragraph,
            Block::Code,
            Block::Paragraph,
        ],
    );
    let init_blocks = e.blocks().to_vec();
    let init_text = e.text.clone();

    // Merge empty leading paragraph into Heading(2): surviving line adopts Heading(2).
    e.set_selection(0, 1);
    e.key(&key_plain(Key::Delete), None);
    assert_eq!(e.text, "heading\npara\nbullet\n\ncode\nafter");
    assert_eq!(
        e.blocks(),
        &[
            Block::Heading(2),
            Block::Paragraph,
            Block::Bullet(0),
            Block::Paragraph,
            Block::Code,
            Block::Paragraph,
        ]
    );

    // Split Heading(2) in the middle: first half stays Heading(2), second becomes Paragraph.
    e.break_history_group();
    e.set_caret(4);
    e.key(&key_enter(false), None);
    assert_eq!(e.text, "head\ning\npara\nbullet\n\ncode\nafter");
    assert_eq!(
        e.blocks(),
        &[
            Block::Heading(2),
            Block::Paragraph,
            Block::Paragraph,
            Block::Bullet(0),
            Block::Paragraph,
            Block::Code,
            Block::Paragraph,
        ]
    );

    // Delete across multiple paragraph boundaries from "para" into "code".
    e.break_history_group();
    let from = e.text.find("ra\n").unwrap();
    let to = e.text.find("de\n").unwrap();
    e.set_selection(from, to);
    e.key(&key_plain(Key::Backspace), None);
    assert_eq!(e.text, "head\ning\npade\nafter");
    assert_eq!(
        e.blocks(),
        &[Block::Heading(2), Block::Paragraph, Block::Paragraph, Block::Paragraph]
    );

    // Insert multi-line paste in the middle of a paragraph.
    e.paste("X\nY\nZ");
    assert_eq!(e.text, "head\ning\npaX\nY\nZde\nafter");
    assert_eq!(
        e.blocks(),
        &[
            Block::Heading(2),
            Block::Paragraph,
            Block::Paragraph,
            Block::Paragraph,
            Block::Paragraph,
            Block::Paragraph,
        ]
    );

    // Undo all 4 steps and verify exact initial state.
    for _ in 0..4 {
        e.undo();
    }
    assert_eq!(e.text, init_text);
    assert_eq!(e.blocks(), init_blocks.as_slice());
    assert_eq!(e.marks(), &[MarkRange { start: 9, end: 13, mark: Mark::Underline }]);

    // Redo all 4 steps.
    for _ in 0..4 {
        e.redo();
    }
    assert_eq!(e.text, "head\ning\npaX\nY\nZde\nafter");
    assert_eq!(e.blocks().len(), 6);
    assert_eq!(e.blocks()[0], Block::Heading(2));
}

#[test]
fn coalesced_typing_deletes_linebreaks_and_cloned_frame_isolation() {
    let mut e = TextEdit::new("base").with_return_inserts_newline(true);

    // Sequential typing + newline + more typing coalesce into one step.
    e.key(&key_text(" "), None);
    let mid_frame = e.clone(); // Shares history Arc before subsequent coalesced writes!
    for ch in ["h", "e", "l", "l", "o"] {
        e.key(&key_text(ch), None);
    }
    e.key(&key_enter(false), None);
    for ch in ["w", "o", "r", "l", "d"] {
        e.key(&key_text(ch), None);
    }
    assert_eq!(e.text, "base hello\nworld");
    assert_eq!(e.history_len(), (1, 0));

    // Mid-run view clone must remain completely unaffected by in-place append coalescing.
    assert_eq!(mid_frame.text, "base ");
    assert_eq!(mid_frame.history_len(), (1, 0));
    let mut mid_undo = mid_frame.clone();
    mid_undo.undo();
    assert_eq!(mid_undo.text, "base");

    // Forward Delete run coalesces, then subsequent typing joins the same Deleting run.
    e.set_caret(5);
    e.key(&key_plain(Key::Delete), None);
    e.key(&key_plain(Key::Delete), None);
    assert_eq!(e.text, "base llo\nworld");
    assert_eq!(e.history_len(), (2, 0));
    e.key(&key_text("H"), None);
    e.key(&key_text("E"), None);
    assert_eq!(e.text, "base HEllo\nworld");
    assert_eq!(e.history_len(), (2, 0));

    // Backward Backspace run starts a new step and coalesces across characters.
    e.key(&key_plain(Key::Backspace), None);
    e.key(&key_plain(Key::Backspace), None);
    assert_eq!(e.text, "base llo\nworld");
    assert_eq!(e.history_len(), (3, 0));

    e.undo();
    assert_eq!(e.text, "base HEllo\nworld");
    e.undo();
    assert_eq!(e.text, "base hello\nworld");
    e.undo();
    assert_eq!(e.text, "base");
    e.redo();
    assert_eq!(e.text, "base hello\nworld");
    e.redo();
    assert_eq!(e.text, "base HEllo\nworld");
    e.redo();
    assert_eq!(e.text, "base llo\nworld");
}

#[test]
fn redo_stack_is_truncated_on_new_edit_and_bytes_stay_accurate() {
    let mut e = TextEdit::from_parts(
        "one\ntwo",
        vec![MarkRange { start: 0, end: 3, mark: Mark::Bold }],
        vec![Block::Quote, Block::Paragraph],
    );
    e.set_caret(e.text.len());
    for word in [" a", " b", " c", " d"] {
        e.break_history_group();
        e.paste(word);
    }
    assert_eq!(e.history_len(), (4, 0));
    e.undo();
    e.undo();
    assert_eq!(e.text, "one\ntwo a b");
    assert_eq!(e.history_len(), (2, 2));

    // New edit after undo discards the 2 redo steps and keeps History::bytes exact.
    e.key(&key_text("!"), None);
    assert_eq!(e.history_len(), (3, 0));
    let expected_bytes: usize = e.history.undo.iter().map(Change::bytes).sum();
    assert_eq!(e.history.bytes, expected_bytes);

    e.redo();
    assert_eq!(e.text, "one\ntwo a b!", "truncated redo does nothing");
    e.undo();
    assert_eq!(e.text, "one\ntwo a b");
    e.undo();
    assert_eq!(e.text, "one\ntwo a");
    e.undo();
    assert_eq!(e.text, "one\ntwo");
}

#[test]
fn large_10k_paragraph_plain_typing_stays_sparse_and_retains_full_undo_history() {
    let lines = 10_000usize;
    let doc = "line\n".repeat(lines - 1) + "line";
    let mut e = TextEdit::new(doc.clone()).with_return_inserts_newline(true);
    assert!(e.blocks.is_empty(), "10k-line plain doc allocates no blocks");
    assert!(!e.blocks.has_cache());

    // 1. Coalesced typing run of 200 characters + newlines at end of 10k-line document.
    for i in 0..200 {
        if i % 50 == 49 {
            e.key(&key_enter(false), None);
        } else {
            e.key(&key_text("a"), None);
        }
    }
    assert!(e.blocks.is_empty());
    assert!(!e.blocks.has_cache());
    assert_eq!(e.history_len(), (1, 0));
    assert_eq!(e.history.undo[0].before.bytes(), 0);
    assert_eq!(e.history.undo[0].after.bytes(), 0);
    e.undo();
    assert_eq!(e.text, doc);

    // 2. HISTORY_STEPS (128) discrete edits on a 10k-line plain doc must NOT exhaust HISTORY_BYTES!
    // Previously each step cloned 2x 10k Blocks (~40 KB) -> evicted at ~25 steps.
    for i in 0..HISTORY_STEPS {
        e.break_history_group();
        let ch = if i % 2 == 0 { "x" } else { "y" };
        e.key(&key_text(ch), None);
    }
    assert_eq!(e.history_len(), (HISTORY_STEPS, 0), "all 128 steps retained within HISTORY_BYTES");
    assert_eq!(e.history.bytes, HISTORY_STEPS, "only the 128 inserted text bytes count");
    assert!(e.blocks.is_empty());

    // 3. Lazy blocks() materializes exact 10k slice and stays in sync across newline insert/delete.
    assert_eq!(e.blocks().len(), lines);
    assert!(e.blocks.has_cache());
    assert_eq!(e.blocks()[0], Block::Paragraph);
    assert_eq!(e.blocks()[lines - 1], Block::Paragraph);
    // Warm cache does not affect equality or Hash.
    let mut uncached = TextEdit::new(e.text.clone()).with_return_inserts_newline(true);
    uncached.set_caret(e.focus);
    let mut no_hist = e.clone();
    no_hist.clear_history();
    assert_eq!(no_hist, uncached);
    assert_eq!(hash_edit(&no_hist), hash_edit(&uncached));

    // Plain single-char edit without newline preserves the warm cache.
    e.key(&key_text("z"), None);
    assert!(e.blocks.has_cache());
    assert_eq!(e.blocks().len(), lines);

    // Newline insert invalidates cache so blocks().len() updates to lines + 1.
    e.key(&key_enter(false), None);
    assert_eq!(e.blocks().len(), lines + 1);
    e.undo();
    assert_eq!(e.blocks().len(), lines);
}

#[test]
fn shared_rich_metadata_arcs_deduplicate_across_discrete_undo_steps() {
    // Build a 2,000-line doc with 500 bold marks on early lines and 1 heading on line 0.
    let mut text = String::from("Heading\n");
    let mut marks = Vec::with_capacity(500);
    for _ in 0..500 {
        let s = text.len();
        text.push_str("bold");
        marks.push(MarkRange { start: s, end: s + 4, mark: Mark::Bold });
        text.push_str(" plain\n");
    }
    for _ in 0..1_500 {
        text.push_str("plain tail line\n");
    }
    let mut blocks = vec![Block::Paragraph; 1 + count_newlines(text.as_bytes())];
    blocks[0] = Block::Heading(1);

    let mut e = TextEdit::from_parts(text, marks, blocks);
    assert_eq!(e.blocks.runs().len(), 1);
    let initial_marks = e.marks.clone();
    let initial_blocks = e.blocks.snapshot_sparse();

    // 80 discrete edits at the end: raw sum of 500 MarkRanges * 80 > 1 MiB, but all share one Arc!
    e.set_caret(e.text.len());
    for _ in 0..80 {
        e.break_history_group();
        e.key(&key_text("!"), None);
    }
    assert_eq!(e.history_len(), (80, 0), "shared Arcs must not evict undo history");
    assert!(e.marks.ptr_eq(&initial_marks), "untouched marks keep the same Arc");
    assert!(e.blocks.ptr_eq(&initial_blocks), "untouched blocks keep the same Arc");
    for c in &e.history.undo {
        assert!(c.before.marks.ptr_eq(&initial_marks));
        assert!(c.after.marks.ptr_eq(&initial_marks));
        assert!(c.before.blocks.ptr_eq(&initial_blocks));
        assert!(c.after.blocks.ptr_eq(&initial_blocks));
    }
    assert!(e.history.unique_bytes() < HISTORY_BYTES);

    // Every step still undoes cleanly.
    for _ in 0..80 {
        e.undo();
    }
    assert_eq!(e.history_len(), (0, 80));
    assert!(e.marks.ptr_eq(&initial_marks));
    assert!(e.blocks.ptr_eq(&initial_blocks));
}

#[cfg(feature = "json")]
#[test]
fn history_json_emits_compact_plain_blocks_and_accepts_legacy_dense_paragraphs() {
    // Plain multi-line doc emits `"k": []` instead of repeating `"p"` per line.
    let mut plain = TextEdit::new("a\nb\nc\nd");
    plain.set_caret(plain.text.len());
    plain.key(&key_text("!"), None);
    let json = plain.history_json(16, 1 << 20).expect("history json");
    let step = &json["undo"][0];
    assert_eq!(step["b"]["k"], serde_json::json!([]));
    assert_eq!(step["a"]["k"], serde_json::json!([]));

    let mut restored = TextEdit::new("a\nb\nc\nd!");
    assert!(restored.restore_history_json(&json));
    restored.undo();
    assert_eq!(restored.text, "a\nb\nc\nd");
    assert!(restored.blocks.is_empty());

    // Legacy v2 JSON with explicit dense `["p", "p", "p", "p"]` restores cleanly and canonicalizes.
    let mut legacy = json.clone();
    legacy["undo"][0]["b"]["k"] = serde_json::json!(["p", "p", "p", "p"]);
    legacy["undo"][0]["a"]["k"] = serde_json::json!(["p", "p", "p", "p"]);
    let mut from_legacy = TextEdit::new("a\nb\nc\nd!");
    assert!(from_legacy.restore_history_json(&legacy));
    assert!(from_legacy.history.undo[0].before.blocks.is_empty());
    assert!(from_legacy.history.undo[0].after.blocks.is_empty());

    // Legacy v2 JSON with wrong non-empty block array length is rejected.
    let mut bad = json;
    bad["undo"][0]["a"]["k"] = serde_json::json!(["p", "p"]);
    let mut target = TextEdit::new("a\nb\nc\nd!");
    assert!(!target.restore_history_json(&bad));

    // Styled multi-line JSON round-trips undo & redo across line splits.
    let mut styled = TextEdit::from_parts(
        "h1\nbody",
        vec![],
        vec![Block::Heading(1), Block::Paragraph],
    );
    styled.set_caret(2);
    styled.key(&key_enter(false), None); // "h1\n\nbody"
    styled.break_history_group();
    styled.set_caret(styled.text.len());
    styled.key(&key_text("!"), None);
    styled.undo(); // Keep 1 undo step and 1 redo step.
    let sjson = styled.history_json(16, 1 << 20).expect("styled json");
    let mut srestored = TextEdit::from_parts(
        styled.text.clone(),
        styled.marks().to_vec(),
        styled.blocks().to_vec(),
    );
    assert!(srestored.restore_history_json(&sjson));
    assert_eq!(srestored.history_len(), (1, 1));
    srestored.undo();
    assert_eq!(srestored.text, "h1\nbody");
    assert_eq!(srestored.blocks(), &[Block::Heading(1), Block::Paragraph]);
    srestored.redo();
    assert_eq!(srestored.text, "h1\n\nbody");
    assert_eq!(srestored.blocks(), &[Block::Heading(1), Block::Paragraph, Block::Paragraph]);
    srestored.redo();
    assert_eq!(srestored.text, "h1\n\nbody!");
}
#[test]
fn sparse_blocks_rule_navigation_and_unshared_history_eviction() {
    // Rule-skipping helpers across leading, interior, contiguous, and trailing rules.
    let sparse = SparseBlocks::from_dense(&[
        Block::Rule,
        Block::Paragraph,
        Block::Rule,
        Block::Rule,
        Block::Quote,
        Block::Rule,
    ]);
    assert_eq!(sparse.find_next_not(0, 6, Block::Rule), Some(1));
    assert_eq!(sparse.find_next_not(1, 6, Block::Rule), Some(4));
    assert_eq!(sparse.find_next_not(4, 6, Block::Rule), None);
    assert_eq!(sparse.find_prev_not(1, Block::Rule), None);
    assert_eq!(sparse.find_prev_not(4, Block::Rule), Some(1));
    assert_eq!(sparse.find_prev_not(6, Block::Rule), Some(4));

    let all_rules = SparseBlocks::from_dense(&[Block::Rule; 4]);
    assert_eq!(all_rules.find_next_not(0, 4, Block::Rule), None);
    assert_eq!(all_rules.find_prev_not(4, Block::Rule), None);

    // Distinct (unshared) large mark slices still evict oldest steps past HISTORY_BYTES.
    let mut text = String::new();
    let mut marks = Vec::with_capacity(2_000);
    for _ in 0..2_000 {
        let s = text.len();
        text.push_str("ab");
        marks.push(MarkRange { start: s, end: s + 1, mark: Mark::Bold });
    }
    let mut e = TextEdit::from_parts(text, marks, vec![Block::Paragraph]);
    // Insert at byte 0 so every edit shifts all 2,000 marks into a distinct Arc slice.
    for _ in 0..30 {
        e.break_history_group();
        e.set_caret(0);
        e.key(&key_text("z"), None);
    }
    assert!(e.history.undo.len() < 30, "unshared mark slices must evict past HISTORY_BYTES");
    assert!(e.history.undo.len() >= 1, "newest step always survives");
    assert!(e.history.unique_bytes() <= HISTORY_BYTES || e.history.undo.len() == 1);
    let after = e.text.clone();
    e.undo();
    assert_eq!(e.text.len(), after.len() - 1);
    e.redo();
    assert_eq!(e.text, after);
}

#[cfg(feature = "json")]
#[test]
fn history_json_bounds_dense_block_output_on_10k_styled_doc() {
    let lines = 10_000usize;
    let text = "x\n".repeat(lines - 1) + "x";
    let mut blocks = vec![Block::Paragraph; lines];
    blocks[0] = Block::Heading(1);
    let mut styled = TextEdit::from_parts(text.clone(), vec![], blocks);
    styled.set_caret(styled.text.len());
    for _ in 0..80 {
        styled.break_history_group();
        styled.key(&key_text("!"), None);
    }
    assert_eq!(styled.history_len(), (80, 0));

    // With max_bytes = 64 KiB, only the mandatory newest step fits (dense `"k"` is ~40 KB/side).
    let bounded = styled.history_json(128, 65_536).expect("styled history json");
    let undo_steps = bounded["undo"].as_array().unwrap().len();
    assert_eq!(undo_steps, 1, "10k styled doc must not dump all 80 dense steps past 64 KiB");
    let serialized_len = serde_json::to_string(&bounded).unwrap().len();
    assert!(
        serialized_len < 200_000,
        "serialized JSON must stay bounded, got {serialized_len} bytes"
    );

    // Larger budget (200 KiB) admits 2 steps (~80 KB each) and stops before the 3rd (~240 KB).
    let two = styled.history_json(128, 200_000).expect("styled history json (200k)");
    assert_eq!(two["undo"].as_array().unwrap().len(), 2);

    // Round-trip restores cleanly.
    let mut restored = TextEdit::from_parts(
        styled.text.clone(),
        styled.marks().to_vec(),
        styled.blocks().to_vec(),
    );
    assert!(restored.restore_history_json(&bounded));
    assert_eq!(restored.history_len(), (1, 0));
    restored.undo();
    assert_eq!(restored.text.len(), styled.text.len() - 1);

    // By contrast, a 10k plain document emits `"k": []` and keeps all 80 steps under 64 KiB.
    let mut plain = TextEdit::new(text);
    plain.set_caret(plain.text.len());
    for _ in 0..80 {
        plain.break_history_group();
        plain.key(&key_text("!"), None);
    }
    let plain_json = plain.history_json(128, 65_536).expect("plain history json");
    assert_eq!(plain_json["undo"].as_array().unwrap().len(), 80);
}

#[cfg(feature = "json")]
#[test]
fn history_partial_eq_ignores_arc_sharing_and_internal_watermarks() {
    let mut live = TextEdit::from_parts(
        "Heading\nbold body\nsoft line\ntail",
        vec![MarkRange { start: 8, end: 12, mark: Mark::Bold }],
        vec![Block::Heading(1), Block::Paragraph, Block::Paragraph, Block::Paragraph],
    )
    .with_soft_breaks(vec![2]);
    live.set_caret(live.text.len());
    for ch in ["1", "2", "3"] {
        live.break_history_group();
        live.key(&key_text(ch), None);
    }
    live.break_history_group();

    let json = live.history_json(32, 1 << 20).expect("history json");
    let mut restored = TextEdit::from_parts(
        live.text.clone(),
        live.marks().to_vec(),
        live.blocks().to_vec(),
    )
    .with_soft_breaks(live.soft_breaks().to_vec());
    restored.set_caret(live.focus);
    assert!(restored.restore_history_json(&json));

    // Restored JSON allocates distinct equal Arcs per side, so `bytes` differs from live!
    assert_ne!(
        live.history.bytes, restored.history.bytes,
        "live shares before/after Arcs while restored JSON creates distinct slices"
    );
    assert_eq!(live.history, restored.history, "History::PartialEq must be pointer-independent");
    assert_eq!(live, restored, "TextEdit::PartialEq must be pointer-independent");
}

#[test]
fn history_trim_watermark_stays_sound_across_coalescing_and_eviction() {
    // 500 shared bold marks (~20 KB); 80 discrete steps push raw `bytes` past 1 MiB while
    // `unique_bytes()` stays ~20 KB.
    let mut text = String::new();
    let mut marks = Vec::with_capacity(500);
    for _ in 0..500 {
        let s = text.len();
        text.push_str("bold ");
        marks.push(MarkRange { start: s, end: s + 4, mark: Mark::Bold });
    }
    let mut e = TextEdit::from_parts(text, marks, vec![Block::Paragraph]);
    e.set_caret(e.text.len());
    for _ in 0..80 {
        e.break_history_group();
        e.key(&key_text("a"), None);
    }
    assert!(e.history.bytes > HISTORY_BYTES);
    let wm_after_discrete = e.history.trim_after_bytes;
    assert!(wm_after_discrete > e.history.bytes, "watermark grants slack above raw bytes");

    // Coalesced pure-text append consumes only 1 byte of slack per keystroke (no watermark drop).
    let bytes_before = e.history.bytes;
    for _ in 0..20 {
        e.key(&key_text("b"), None);
    }
    assert_eq!(e.history.bytes, bytes_before + 20);
    assert_eq!(e.history.trim_after_bytes, wm_after_discrete);

    // Undo half the stack, then push genuinely distinct (unshared) mark slices at byte 0:
    // clearing redo lowers the watermark so eviction still enforces HISTORY_BYTES strictly.
    for _ in 0..40 {
        e.undo();
    }
    for _ in 0..60 {
        e.break_history_group();
        e.set_caret(0);
        e.key(&key_text("z"), None);
    }
    assert!(e.history.unique_bytes() <= HISTORY_BYTES || e.history.undo.len() == 1);
    let expected_raw: usize = e.history.undo.iter().map(Change::bytes).sum();
    assert_eq!(e.history.bytes, expected_raw);
}

#[test]
fn marks_are_canonical_matches_normalize_marks_and_splice_normalizes_blocks() {
    // Lines:
    // 0: "para\n"  (0..5)   Paragraph
    // 1: "head\n"  (5..10)  Heading(1)
    // 2: "code\n"  (10..15) Code
    // 3: "\n"      (15..16) Rule (empty)
    // 4: "tail"    (16..20) Paragraph
    let text = "para\nhead\ncode\n\ntail";
    let blocks = vec![
        Block::Paragraph,
        Block::Heading(1),
        Block::Code,
        Block::Rule,
        Block::Paragraph,
    ];
    let cases: &[(&str, Vec<MarkRange>, bool)] = &[
        // Ending strictly at Heading start and starting at tail start -> canonical.
        (
            "adjacent-boundaries",
            vec![
                MarkRange { start: 0, end: 5, mark: Mark::Bold },
                MarkRange { start: 16, end: 20, mark: Mark::Italic },
            ],
            true,
        ),
        // Italic spanning across Paragraph + Heading(1) (stops before Code) -> canonical!
        (
            "italic-spans-heading",
            vec![MarkRange { start: 0, end: 10, mark: Mark::Italic }],
            true,
        ),
        // Bold inside Heading(1) -> must be stripped (not canonical).
        (
            "bold-in-heading",
            vec![MarkRange { start: 5, end: 9, mark: Mark::Bold }],
            false,
        ),
        // Bold spanning Paragraph into Heading(1) -> must be trimmed (not canonical).
        (
            "bold-spans-into-heading",
            vec![MarkRange { start: 2, end: 7, mark: Mark::Bold }],
            false,
        ),
        // Italic spanning from Paragraph through Heading and into Code -> not canonical.
        (
            "italic-spans-into-code",
            vec![MarkRange { start: 0, end: 12, mark: Mark::Italic }],
            false,
        ),
        // Mark covering only the empty Rule line's newline -> not canonical.
        (
            "mark-on-rule-newline",
            vec![MarkRange { start: 15, end: 16, mark: Mark::Underline }],
            false,
        ),
        // Italic spanning across Rule into tail -> not canonical.
        (
            "italic-spans-rule",
            vec![MarkRange { start: 15, end: 18, mark: Mark::Italic }],
            false,
        ),
        // Italic inside Heading alongside unrelated Bold in Paragraph & tail -> canonical.
        (
            "mixed-valid-around-stripped",
            vec![
                MarkRange { start: 0, end: 4, mark: Mark::Bold },
                MarkRange { start: 5, end: 9, mark: Mark::Italic },
                MarkRange { start: 16, end: 20, mark: Mark::Bold },
            ],
            true,
        ),
    ];

    for (name, marks, expect_unchanged) in cases {
        let mut e = TextEdit::new(text).rich();
        e.blocks.set_dense(&blocks);
        e.marks = SharedSlice::from_vec(marks.clone());
        let before_arc = e.marks.clone();
        e.normalize_marks();
        assert_eq!(
            e.marks.as_slice() == marks.as_slice(),
            *expect_unchanged,
            "{name}: normalize_marks parity"
        );
        if *expect_unchanged {
            assert!(e.marks.ptr_eq(&before_arc), "{name}: canonical marks keep same Arc");
        }
        // Idempotent: a second pass always keeps the exact same Arc.
        let canon_arc = e.marks.clone();
        e.normalize_marks();
        assert!(e.marks.ptr_eq(&canon_arc), "{name}: second normalize_marks is zero-alloc");
    }

    // SparseBlocks::splice_lines normalizes unnormalized block levels directly.
    let mut sb = SparseBlocks::default();
    assert!(sb.splice_lines(0, 0, Block::Bullet(200), 2, Block::Heading(99)));
    assert_eq!(sb.get(0), Block::Bullet(MAX_LIST_LEVEL));
    assert_eq!(sb.get(1), Block::Heading(MAX_HEADING_LEVEL));
    assert_eq!(sb.get(2), Block::Heading(MAX_HEADING_LEVEL));
}
#[test]
fn sequential_typing_with_view_snapshots_keeps_history_cow_unshared() {
    let mut edit = TextEdit::new("hello\nworld");
    let other = TextEdit::new("hello\nworld");
    assert!(!edit.same_model(&other), "distinct TextEdit models have distinct model_ids");
    assert!(edit.same_model(&edit.view_snapshot()), "view_snapshot preserves model identity");
    assert!(!edit.view_snapshot().same_model(&other.view_snapshot()), "two snapshots stay distinct");
    let weak = edit.view_snapshot().weak_history();
    assert!(edit.matches_history(&weak));
    assert!(!other.matches_history(&weak));

    edit.set_caret(5);
    let rev0 = edit.content_revision();
    let hash0 = edit.text_fingerprint().1;
    assert_eq!(edit.last_edit(), None);

    // First keystroke starts the typing run and allocates a private History Arc.
    let key = |s: &str| KeyEvent { key: Key::Text(s.into()), mods: Mods::default() };
    edit.key(&key("!"), None);
    assert_eq!(edit.text, "hello!\nworld");
    let rev1 = edit.content_revision();
    let hash1 = edit.text_fingerprint().1;
    assert_eq!(rev1, rev0 + 1);
    assert_eq!(
        edit.last_edit(),
        Some(LastEdit { prev_rev: rev0, new_rev: rev1, prev_hash: hash0, new_hash: hash1, at: 5, removed: 0, inserted: 1 }),
    );
    assert_eq!(Arc::strong_count(&edit.history), 1);
    assert_eq!(Arc::weak_count(&edit.history), 0);
    let history_ptr = Arc::as_ptr(&edit.history);
    let inserted_ptr = Arc::as_ptr(&edit.history.undo.back().unwrap().inserted);

    // Interleave view snapshots on every frame while typing sequentially: detached history keeps
    // `Arc::strong_count(&edit.history) == 1` and `weak_count == 0` so `Arc::make_mut` and
    // `append_wiped` mutate in place.
    for ch in ["a", "b", "c", "d"] {
        let snap = edit.view_snapshot();
        assert_eq!(snap.text, edit.text);
        assert_eq!(snap.content_revision(), edit.content_revision());
        assert_eq!(snap.last_edit(), edit.last_edit());
        assert!(snap.same_model(&edit));
        assert_eq!(Arc::strong_count(&edit.history), 1, "view_snapshot must not share app history Arc");
        assert_eq!(Arc::weak_count(&edit.history), 0, "view_snapshot must not take weak ref to history");

        let before_rev = edit.content_revision();
        let before_hash = edit.text_fingerprint().1;
        let before_pos = edit.focus;
        let before_stamp = edit.caret_stamp();
        edit.key(&key(ch), None);
        drop(snap);

        assert_eq!(Arc::strong_count(&edit.history), 1);
        assert_eq!(Arc::as_ptr(&edit.history), history_ptr, "history Arc must mutate in place with 0 clones");
        assert_eq!(edit.content_revision(), before_rev + 1);
        let want = LastEdit { prev_rev: before_rev, new_rev: before_rev + 1, prev_hash: before_hash, new_hash: edit.text_fingerprint().1, at: before_pos as u32, removed: 0, inserted: ch.len() as u32 };
        assert_eq!(edit.last_edit(), Some(want));
        assert!(!before_stamp.same_carets(&edit.caret_stamp()));
    }
    assert_eq!(edit.text, "hello!abcd\nworld");
    assert_eq!(edit.history_len(), (1, 0), "sequential typing coalesces into one undo step");
    assert_eq!(Arc::as_ptr(&edit.history.undo.back().unwrap().inserted), inserted_ptr);

    // Undo and redo remain exact and keep `content_revision` + `last_edit` accurate.
    let (rev_u, hash_u) = (edit.content_revision(), edit.text_fingerprint().1);
    edit.undo();
    assert_eq!(edit.text, "hello\nworld");
    assert_eq!(edit.content_revision(), rev_u + 1);
    assert_eq!(edit.last_edit(), Some(LastEdit { prev_rev: rev_u, new_rev: rev_u + 1, prev_hash: hash_u, new_hash: edit.text_fingerprint().1, at: 5, removed: 5, inserted: 0 }));

    let (rev_r, hash_r) = (edit.content_revision(), edit.text_fingerprint().1);
    edit.redo();
    assert_eq!(edit.text, "hello!abcd\nworld");
    assert_eq!(edit.content_revision(), rev_r + 1);
    assert_eq!(edit.last_edit(), Some(LastEdit { prev_rev: rev_r, new_rev: rev_r + 1, prev_hash: hash_r, new_hash: edit.text_fingerprint().1, at: 5, removed: 0, inserted: 5 }));

    // Metadata-only undo (toggling a mark without changing text bytes) must not bump content_revision.
    let mut rich = TextEdit::new("hello").rich();
    rich.set_selection(0, 5);
    rich.toggle_mark(Mark::Bold);
    let rev_before_meta_undo = rich.content_revision();
    rich.undo();
    assert_eq!(rich.content_revision(), rev_before_meta_undo, "metadata-only undo must not bump content_revision");
}
