use super::edit::{reset_snapshot_calls, snapshot_calls};
use super::hunks::push_trimmed_hunk;
use super::{Change, EditKind, HISTORY_BYTES, HISTORY_STEPS, History, Hunk, Meta};
use crate::budget::EditOrigin;
use crate::{Block, Caret, Key, KeyEvent, Mark, MarkRange, Mods, TextEdit};

fn key_text(s: &str) -> KeyEvent {
    KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }
}

fn key_plain(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn assert_history_bytes_exact(e: &TextEdit) {
    let expected: usize =
        e.history.undo.iter().chain(e.history.redo.iter()).map(Change::bytes).sum();
    assert_eq!(e.history.bytes, expected, "tracked history bytes must equal sum of Change::bytes");
}

#[test]
fn multi_caret_distant_edits_stay_compact_and_preserve_prior_history() {
    let n = 2 * HISTORY_BYTES;
    let orig = "a".repeat(n);
    let mut e = TextEdit::new(orig.clone());
    e.set_caret(n / 2);
    e.insert("P");
    e.break_history_group();
    let prior = e.text.clone();
    assert_eq!(e.history_len(), (1, 0));

    let (c0, c1) = (10usize, prior.len() - 10);
    e.set_carets(Caret::caret(c0), [Caret::caret(c1)]);

    const STEPS: usize = 20;
    reset_snapshot_calls();
    for _ in 0..STEPS {
        e.break_history_group();
        e.insert("X");
    }
    assert_eq!(snapshot_calls(), 0, "multi-caret edits must not clone full text into Snapshot");
    assert_eq!(e.history_len(), (1 + STEPS, 0), "distant multi-caret edits must not wipe history");
    assert!(
        e.history.unique_bytes() < 4096,
        "expected compact disjoint hunks, got {} bytes",
        e.history.unique_bytes()
    );
    for step in e.history.undo.iter().skip(1) {
        assert_eq!(step.extra.len(), 1);
        assert!(step.shifts.is_empty(), "matching hunk shifts should stay omitted");
    }
    assert_history_bytes_exact(&e);

    let final_text = e.text.clone();
    let final_carets = vec![Caret::caret(c0 + STEPS), Caret::caret(c1 + 2 * STEPS)];
    assert_eq!(e.carets(), final_carets);

    for i in (0..STEPS).rev() {
        let rev = e.content_revision();
        e.undo();
        assert_eq!(e.content_revision(), rev + 1);
        assert_eq!(e.last_edit(), None);
        assert_eq!(e.carets(), vec![Caret::caret(c0 + i), Caret::caret(c1 + 2 * i)]);
    }
    assert_eq!(e.text, prior);
    assert_history_bytes_exact(&e);

    e.undo();
    assert_eq!(e.text, orig);
    assert_eq!(e.history_len(), (0, 1 + STEPS));

    for _ in 0..=STEPS {
        e.redo();
    }
    assert_eq!(e.text, final_text);
    assert_eq!(e.carets(), final_carets);
    assert_eq!(e.history_len(), (1 + STEPS, 0));
    assert_history_bytes_exact(&e);
}

#[test]
fn multi_caret_coalesced_typing_and_backspace_delete_keep_gap_out_of_history() {
    let n = HISTORY_BYTES + 4096;
    let orig = "a".repeat(n);
    let mut e = TextEdit::new(orig.clone());
    e.set_carets(Caret::caret(8), [Caret::caret(n - 8)]);

    reset_snapshot_calls();
    for ch in ["x", "y", "z"] {
        e.key(&key_text(ch), None);
    }
    assert_eq!(snapshot_calls(), 0);
    assert_eq!(e.history_len(), (1, 0), "consecutive multi-caret typing must coalesce");
    assert_eq!(e.history.undo.back().expect("step").extra.len(), 1);
    assert!(
        e.history.unique_bytes() < 1024,
        "coalesced multi-caret typing must not store gap, got {} bytes",
        e.history.unique_bytes()
    );
    assert_eq!(e.text.len(), n + 6);
    assert_eq!(e.carets(), vec![Caret::caret(11), Caret::caret(n - 2)]);
    assert_history_bytes_exact(&e);
    let after_type = e.text.clone();

    e.undo();
    assert_eq!(e.text, orig);
    assert_eq!(e.carets(), vec![Caret::caret(8), Caret::caret(n - 8)]);
    e.redo();
    assert_eq!(e.text, after_type);
    assert_eq!(e.carets(), vec![Caret::caret(11), Caret::caret(n - 2)]);

    reset_snapshot_calls();
    e.key(&key_plain(Key::Backspace), None);
    e.key(&key_plain(Key::Delete), None);
    assert_eq!(snapshot_calls(), 0);
    assert_eq!(e.history_len(), (2, 0), "consecutive multi-caret deletions must coalesce");
    assert!(
        e.history.unique_bytes() < 2048,
        "coalesced multi-caret delete must not store gap, got {} bytes",
        e.history.unique_bytes()
    );
    assert_eq!(e.text.len(), n + 2);
    assert_eq!(e.carets(), vec![Caret::caret(10), Caret::caret(n - 5)]);
    assert_history_bytes_exact(&e);
    let after_del = e.text.clone();

    e.undo();
    assert_eq!(e.text, after_type);
    e.undo();
    assert_eq!(e.text, orig);
    assert_eq!(e.carets(), vec![Caret::caret(8), Caret::caret(n - 8)]);
    e.redo();
    e.redo();
    assert_eq!(e.text, after_del);
    assert_eq!(e.carets(), vec![Caret::caret(10), Caret::caret(n - 5)]);
    assert_history_bytes_exact(&e);
}

#[test]
fn multi_caret_mixed_lengths_utf8_abutting_and_shift_cancel_parity() {
    // Unequal-length replacements with multi-byte UTF-8 and line-matched multi-paste.
    let orig = "éa中b😀cè";
    let mut e = TextEdit::new(orig);
    e.set_carets(
        Caret::selection(0, 2),
        [Caret::caret(3), Caret::selection(7, 11), Caret::selection(12, 14)],
    );
    let before_carets = e.carets();
    reset_snapshot_calls();
    e.paste("è\n漢字\n\n🦀👍");
    assert_eq!(snapshot_calls(), 0);
    assert_eq!(e.text, "èa漢字中bc🦀👍");
    let after_text = e.text.clone();
    let after_carets = e.carets();
    assert_eq!(e.history.undo.back().expect("step").extra.len(), 3);
    assert_history_bytes_exact(&e);

    #[cfg(feature = "json")]
    {
        let json = e.history_json(8, HISTORY_BYTES).expect("history json");
        assert_eq!(json["undo"][0]["h"].as_array().expect("hunks").len(), 4);
        let mut restored = TextEdit::new(after_text.clone());
        restored.set_carets(after_carets[0], after_carets[1..].iter().copied());
        assert!(restored.restore_history_json(&json));
        restored.undo();
        assert_eq!((restored.text.as_str(), restored.carets()), (orig, before_carets.clone()));
        restored.redo();
        assert_eq!((restored.text.as_str(), restored.carets()), (after_text.as_str(), after_carets.clone()));
    }

    for _ in 0..2 {
        e.undo();
        assert_eq!((e.text.as_str(), e.carets()), (orig, before_carets.clone()));
        e.redo();
        assert_eq!((e.text.as_str(), e.carets()), (after_text.as_str(), after_carets.clone()));
    }

    // Abutting non-empty selections merge into a single strictly-disjoint hunk.
    let mut abut = TextEdit::new("abcd");
    abut.set_carets(Caret::selection(0, 2), [Caret::selection(2, 4)]);
    abut.apply_multi_replace(
        vec![(0, true, (0, 2), "XY".into()), (1, false, (2, 4), "ZW".into())],
        EditKind::Other,
        None,
        false,
        EditOrigin::Programmatic,
    );
    assert_eq!(abut.text, "XYZW");
    assert!(abut.history.undo.back().expect("step").extra.is_empty());
    assert_history_bytes_exact(&abut);
    #[cfg(feature = "json")]
    {
        let json = abut.history_json(8, HISTORY_BYTES).expect("abut json");
        assert!(json["undo"][0].get("h").is_none());
        let mut restored = TextEdit::new("XYZW");
        assert!(restored.restore_history_json(&json));
        restored.undo();
        assert_eq!(restored.text, "abcd");
    }
    abut.undo();
    assert_eq!(abut.text, "abcd");
    abut.redo();
    assert_eq!(abut.text, "XYZW");

    // Abutting selections whose trimmed cores leave an untouched byte stay disjoint.
    let mut trimmed = TextEdit::new("abcd");
    trimmed.apply_multi_replace(
        vec![(0, true, (0, 2), "aX".into()), (1, false, (2, 4), "cY".into())],
        EditKind::Other,
        None,
        false,
        EditOrigin::Programmatic,
    );
    assert_eq!(trimmed.text, "aXcY");
    assert_eq!(trimmed.history.undo.back().expect("step").extra.len(), 1);
    trimmed.undo();
    assert_eq!(trimmed.text, "abcd");
    trimmed.redo();
    assert_eq!(trimmed.text, "aXcY");

    // Shift-cancelling multi-caret edit records no phantom undo step and preserves redo.
    let mut cancel = TextEdit::new("aaaa");
    cancel.set_caret(4);
    cancel.insert("!");
    cancel.undo();
    assert_eq!(cancel.history_len(), (0, 1));
    cancel.apply_multi_replace(
        vec![(0, true, (0, 1), String::new()), (1, false, (4, 4), "a".into())],
        EditKind::Other,
        None,
        false,
        EditOrigin::Programmatic,
    );
    assert_eq!(cancel.text, "aaaa");
    assert_eq!(cancel.history_len(), (0, 1));
    assert_history_bytes_exact(&cancel);

    // Shift-cancelling edit that drops a pill still records an attribute-only undo step
    // and preserves raw display-transform shifts across undo and redo.
    let mut pill = TextEdit::from_parts(
        "aaaa",
        vec![MarkRange::new(0..1, Mark::Pill("p:1".into()))],
        vec![Block::Paragraph],
    )
    .with_replacements([(2..3, "R")])
    .rich();
    pill.apply_multi_replace(
        vec![(0, true, (0, 1), String::new()), (1, false, (4, 4), "a".into())],
        EditKind::Other,
        None,
        false,
        EditOrigin::Programmatic,
    );
    assert_eq!(pill.text, "aaaa");
    assert!(pill.marks().is_empty());
    assert_eq!(pill.replacements(), &[(1..2, "R".to_owned())]);
    assert_eq!(pill.history_len(), (1, 0));
    let step = pill.history.undo.back().expect("step");
    assert!(step.extra.is_empty() && step.removed.is_empty() && step.inserted.is_empty());
    assert_eq!(step.shifts.len(), 2);
    assert_history_bytes_exact(&pill);
    let rev = pill.content_revision();
    pill.undo();
    assert_eq!(pill.content_revision(), rev);
    assert_eq!(pill.marks().len(), 1);
    assert_eq!(pill.replacements(), &[(2..3, "R".to_owned())]);
    pill.redo();
    assert_eq!(pill.content_revision(), rev);
    assert!(pill.marks().is_empty());
    assert_eq!(pill.replacements(), &[(1..2, "R".to_owned())]);
    assert_history_bytes_exact(&pill);

    // Coalesced multi-caret delete + type that cancel to identical text clear their hunks,
    // keep `history.bytes` exact, preserve raw shifts, and skip bumping `content_revision`.
    let mut coal = TextEdit::new("aaaa").with_replacements([(2..3, "R")]);
    coal.set_carets(Caret::selection(0, 2), [Caret::caret(4)]);
    coal.key(&key_plain(Key::Delete), None);
    assert_eq!(coal.text, "aa");
    assert_eq!(coal.replacements(), &[(0..1, "R".to_owned())]);
    coal.key(&key_text("a"), None);
    assert_eq!(coal.text, "aaaa");
    assert_eq!(coal.replacements(), &[(1..2, "R".to_owned())]);
    assert_eq!(coal.history_len(), (1, 0));
    let coal_step = coal.history.undo.back().expect("coalesced step");
    assert!(
        coal_step.extra.is_empty()
            && coal_step.removed.is_empty()
            && coal_step.inserted.is_empty()
    );
    assert_history_bytes_exact(&coal);
    let coal_rev = coal.content_revision();
    coal.undo();
    assert_eq!(coal.content_revision(), coal_rev);
    assert_eq!(coal.text, "aaaa");
    assert_eq!(coal.carets(), vec![Caret::selection(0, 2), Caret::caret(4)]);
    assert_eq!(coal.replacements(), &[(2..3, "R".to_owned())]);
    coal.redo();
    assert_eq!(coal.content_revision(), coal_rev);
    assert_eq!(coal.text, "aaaa");
    assert_eq!(coal.carets(), vec![Caret::caret(1), Caret::caret(4)]);
    assert_eq!(coal.replacements(), &[(1..2, "R".to_owned())]);
    assert_history_bytes_exact(&coal);

    // Identity multi-caret edit records no step and preserves redo.
    let mut noop = TextEdit::new("foo bar foo");
    noop.insert("?");
    noop.undo();
    assert_eq!(noop.history_len(), (0, 1));
    noop.apply_multi_replace(
        vec![(0, true, (0, 3), "foo".into()), (1, false, (8, 11), "foo".into())],
        EditKind::Other,
        None,
        false,
        EditOrigin::Programmatic,
    );
    assert_eq!(noop.history_len(), (0, 1));
}

#[test]
fn push_trimmed_hunk_and_slice_before_edge_cases() {
    let mut hunks: Vec<Hunk> = Vec::new();
    push_trimmed_hunk(&mut hunks, 0, "same", "same");
    assert!(hunks.is_empty());

    // Touching inverse pair cancels completely.
    push_trimmed_hunk(&mut hunks, 2, "", "x");
    push_trimmed_hunk(&mut hunks, 2, "x", "");
    assert!(hunks.is_empty());

    // Touching non-cancelling hunks merge and stay UTF-8 boundary aligned.
    push_trimmed_hunk(&mut hunks, 0, "é", "è");
    push_trimmed_hunk(&mut hunks, 2, "ab", "aZ");
    assert_eq!(hunks.len(), 2, "trimmed `ab`->`aZ` leaves untouched `a` at byte 2");
    assert_eq!((hunks[0].at, hunks[0].removed.as_str(), hunks[0].inserted.as_str()), (0, "é", "è"));
    assert_eq!((hunks[1].at, hunks[1].removed.as_str(), hunks[1].inserted.as_str()), (3, "b", "Z"));

    // Directly touching trimmed hunks merge into one.
    let mut merged = Vec::new();
    push_trimmed_hunk(&mut merged, 0, "é", "è");
    push_trimmed_hunk(&mut merged, 2, "b", "Z");
    assert_eq!(merged.len(), 1);
    assert_eq!((merged[0].at, merged[0].removed.as_str(), merged[0].inserted.as_str()), (0, "éb", "èZ"));

    // Exhaustive `slice_before` check across monotonic and out-of-order queries with UTF-8.
    let before = "éa中b😀cè";
    let mut slice_hunks = Vec::new();
    push_trimmed_hunk(&mut slice_hunks, 0, "é", "XX");
    push_trimmed_hunk(&mut slice_hunks, 3, "", "漢");
    push_trimmed_hunk(&mut slice_hunks, 6, "b😀", "y");
    let after_expected = "XXa漢中ycè";
    let change = Change::from_hunks(
        slice_hunks,
        [before.len(), after_expected.len()],
        Meta::default(),
        Meta::default(),
        Vec::new(),
    );
    let after = change.apply_to(before, false, false);
    assert_eq!(after, after_expected);
    assert_eq!(after.len(), 13);

    let bounds: Vec<usize> = before.char_indices().map(|(i, _)| i).chain([before.len()]).collect();
    let mut cursor = (0usize, 0isize);
    for &s in &bounds {
        for &e in &bounds {
            if s <= e {
                assert_eq!(change.slice_before(&after, s, e, &mut cursor), &before[s..e]);
            }
        }
    }
    // Reverse order verifies cursor reset when querying before cached hunk.
    for &s in bounds.iter().rev() {
        for &e in bounds.iter().rev() {
            if s <= e {
                assert_eq!(change.slice_before(&after, s, e, &mut cursor), &before[s..e]);
            }
        }
    }
}

#[test]
fn zero_copy_attr_undo_skips_text_snapshot_and_shares_untouched_arcs() {
    let mut text = String::from("alpha\n\nbeta\n");
    text.push_str(&"line\n".repeat(4096));
    let line_count = 1 + text.bytes().filter(|&b| b == b'\n').count();
    let mut blocks = vec![Block::Paragraph; line_count];
    blocks[0] = Block::Quote;
    let mut e = TextEdit::from_parts(
        text.clone(),
        vec![MarkRange::new(0..5, Mark::Bold)],
        blocks,
    )
    .with_soft_breaks(vec![2])
    .rich();

    let rev0 = e.content_revision();
    let orig_blocks_arc = e.blocks.snapshot_sparse();
    let orig_soft_arc = e.soft_breaks.clone();
    let mut states = vec![(e.marks().to_vec(), e.blocks().to_vec(), e.soft_breaks().to_vec())];

    reset_snapshot_calls();
    e.set_selection(0, 5);
    e.set_mark(Mark::Italic);
    assert_eq!(snapshot_calls(), 0);
    let step = e.history.undo.back().expect("set_mark step");
    assert!(step.removed.is_empty() && step.inserted.is_empty() && step.extra.is_empty());
    assert!(step.before.blocks.ptr_eq(&orig_blocks_arc));
    assert!(step.after.blocks.ptr_eq(&orig_blocks_arc));
    assert!(step.before.soft_breaks.ptr_eq(&orig_soft_arc));
    assert!(step.after.soft_breaks.ptr_eq(&orig_soft_arc));
    states.push((e.marks().to_vec(), e.blocks().to_vec(), e.soft_breaks().to_vec()));

    // No-op mark removal must not record a step or clone text.
    let len_before_noop = e.history_len();
    e.remove_mark(&Mark::Strike);
    assert_eq!(snapshot_calls(), 0);
    assert_eq!(e.history_len(), len_before_noop);

    e.remove_mark(&Mark::Italic);
    assert_eq!(snapshot_calls(), 0);
    states.push((e.marks().to_vec(), e.blocks().to_vec(), e.soft_breaks().to_vec()));

    let marks_before_block = e.marks.clone();
    e.set_caret(0);
    e.set_block(Block::Bullet(0));
    assert_eq!(snapshot_calls(), 0);
    let blk_step = e.history.undo.back().expect("set_block step");
    assert!(blk_step.before.marks.ptr_eq(&marks_before_block));
    assert!(blk_step.after.marks.ptr_eq(&marks_before_block));
    states.push((e.marks().to_vec(), e.blocks().to_vec(), e.soft_breaks().to_vec()));

    assert!(e.indent_list());
    assert_eq!(snapshot_calls(), 0);
    states.push((e.marks().to_vec(), e.blocks().to_vec(), e.soft_breaks().to_vec()));

    assert!(e.outdent_list());
    assert_eq!(snapshot_calls(), 0);
    states.push((e.marks().to_vec(), e.blocks().to_vec(), e.soft_breaks().to_vec()));

    // Outdenting at level 0 is a no-op and must not add an undo step.
    let len_before_outdent = e.history_len();
    assert!(e.outdent_list());
    assert_eq!(snapshot_calls(), 0);
    assert_eq!(e.history_len(), len_before_outdent);

    // Setting Block::Rule on empty line 1 (`byte 6`).
    e.set_caret(6);
    e.set_block(Block::Rule);
    assert_eq!(snapshot_calls(), 0);
    assert_eq!(e.blocks()[1], Block::Rule);
    states.push((e.marks().to_vec(), e.blocks().to_vec(), e.soft_breaks().to_vec()));
    assert_history_bytes_exact(&e);

    for expected in states.iter().rev().skip(1) {
        e.undo();
        assert_eq!(e.content_revision(), rev0, "attr-only undo must not bump content_revision");
        assert_eq!(e.marks(), expected.0.as_slice());
        assert_eq!(e.blocks(), expected.1.as_slice());
        assert_eq!(e.soft_breaks(), expected.2.as_slice());
    }
    assert_eq!(e.text, text);
    for expected in states.iter().skip(1) {
        e.redo();
        assert_eq!(e.content_revision(), rev0, "attr-only redo must not bump content_revision");
        assert_eq!(e.marks(), expected.0.as_slice());
        assert_eq!(e.blocks(), expected.1.as_slice());
        assert_eq!(e.soft_breaks(), expected.2.as_slice());
    }
    assert_history_bytes_exact(&e);
}

#[test]
fn ranged_single_span_paths_skip_text_snapshot_and_round_trip() {
    fn check_round_trip(e: &mut TextEdit, orig_text: &str, orig_marks: &[MarkRange], orig_blocks: &[Block]) {
        assert_eq!(snapshot_calls(), 0);
        assert_eq!(e.history_len(), (1, 0));
        assert_history_bytes_exact(e);
        let after = (e.text.clone(), e.marks().to_vec(), e.blocks().to_vec());
        e.undo();
        assert_eq!((e.text.as_str(), e.marks(), e.blocks()), (orig_text, orig_marks, orig_blocks));
        e.redo();
        assert_eq!((e.text.as_str(), e.marks(), e.blocks()), (after.0.as_str(), after.1.as_slice(), after.2.as_slice()));
        assert_history_bytes_exact(e);
    }

    // replace_with_pill
    let mut pill = TextEdit::new("hello @q world").rich();
    reset_snapshot_calls();
    pill.replace_with_pill(6..8, "u:1", "@query");
    check_round_trip(&mut pill, "hello @q world", &[], &[Block::Paragraph]);

    // insert_rule across all 4 branches (empty middle, empty last, line start, mid-line selection).
    for (src, a, b, blocks) in [
        ("a\n\nb", 2usize, 2usize, vec![Block::Paragraph; 3]),
        ("a\n", 2, 2, vec![Block::Paragraph; 2]),
        ("abc\ndef", 4, 4, vec![Block::Paragraph; 2]),
        ("abcd", 1, 3, vec![Block::Paragraph]),
    ] {
        let mut r = TextEdit::new(src).rich();
        r.set_selection(a, b);
        reset_snapshot_calls();
        r.insert_rule();
        check_round_trip(&mut r, src, &[], &blocks);
    }

    // paste_html: single-line, multi-line, and `<hr>` at line start and mid-line.
    let mut sl = TextEdit::new("pre suf").rich();
    sl.set_single_line(true);
    sl.set_selection(4, 7);
    reset_snapshot_calls();
    sl.paste_html("<b>new</b>", "new");
    check_round_trip(&mut sl, "pre suf", &[], &[Block::Paragraph]);

    let mut ml = TextEdit::new("head tail").rich();
    ml.set_selection(5, 9);
    reset_snapshot_calls();
    ml.paste_html("<p>one</p><p><i>two</i></p>", "one\ntwo");
    check_round_trip(&mut ml, "head tail", &[], &[Block::Paragraph]);

    for pos in [0usize, 2usize] {
        let mut hr = TextEdit::new("abcd").rich();
        hr.set_caret(pos);
        reset_snapshot_calls();
        hr.paste_html("<hr>", "");
        assert!(hr.blocks().contains(&Block::Rule));
        check_round_trip(&mut hr, "abcd", &[], &[Block::Paragraph]);
    }

    // insert_drag_slice_at: single-line and multi-line rich drops.
    let mut src = TextEdit::from_parts(
        "hi\nbye",
        vec![MarkRange::new(0..2, Mark::Bold)],
        vec![Block::Paragraph, Block::Bullet(0)],
    )
    .with_soft_breaks(vec![1])
    .rich();
    src.set_selection(0, 6);
    let slice = src.extract_drag_slice().expect("drag slice");

    let mut d_sl = TextEdit::new("ab").rich();
    d_sl.set_single_line(true);
    reset_snapshot_calls();
    assert!(d_sl.insert_drag_slice_at(1, &slice).is_some());
    check_round_trip(&mut d_sl, "ab", &[], &[Block::Paragraph]);

    let mut d_ml = TextEdit::new("ab").rich();
    reset_snapshot_calls();
    assert!(d_ml.insert_drag_slice_at(1, &slice).is_some());
    check_round_trip(&mut d_ml, "ab", &[], &[Block::Paragraph]);

    // leave_trailing_block via Down arrow at end of trailing code block.
    let mut code = TextEdit::from_parts("code", vec![], vec![Block::Code]).rich();
    code.set_caret(4);
    reset_snapshot_calls();
    code.key(&key_plain(Key::Down), None);
    assert_eq!(code.text, "code\n");
    assert_eq!(code.blocks(), &[Block::Code, Block::Paragraph]);
    check_round_trip(&mut code, "code", &[], &[Block::Code]);

    // replace_text_recorded: distinct text and same text clearing marks.
    let mut rep = TextEdit::new("draft-1").rich();
    reset_snapshot_calls();
    rep.replace_text_recorded("draft-2");
    check_round_trip(&mut rep, "draft-1", &[], &[Block::Paragraph]);

    let bold = vec![MarkRange::new(0..4, Mark::Bold)];
    let mut rep_same = TextEdit::from_parts("same", bold.clone(), vec![Block::Paragraph]).rich();
    reset_snapshot_calls();
    rep_same.replace_text_recorded("same");
    assert!(rep_same.marks().is_empty());
    check_round_trip(&mut rep_same, "same", &bold, &[Block::Paragraph]);
}

#[test]
fn multi_caret_redo_clear_eviction_and_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TextEdit>();
    assert_send_sync::<History>();

    // Redo truncation keeps `history.bytes` exact without underflow.
    let mut e = TextEdit::new("01234567890123456789");
    e.set_carets(Caret::caret(2), [Caret::caret(18)]);
    e.insert("A");
    e.insert("B");
    assert_eq!(e.history_len(), (2, 0));
    e.undo();
    assert_eq!(e.history_len(), (1, 1));
    e.insert("C");
    assert_eq!(e.history_len(), (2, 0));
    assert_history_bytes_exact(&e);
    e.undo();
    e.undo();
    assert_eq!(e.text, "01234567890123456789");

    // Step-cap eviction at `HISTORY_STEPS`.
    let mut capped = TextEdit::new("a".repeat(256));
    capped.set_carets(Caret::caret(4), [Caret::caret(250)]);
    for _ in 0..HISTORY_STEPS + 5 {
        capped.insert("k");
    }
    assert_eq!(capped.history_len(), (HISTORY_STEPS, 0));
    assert!(capped.history.unique_bytes() <= HISTORY_BYTES);
    assert_history_bytes_exact(&capped);

    // Oversized multi-caret payload evicts prior steps while retaining the newest step.
    let mut over = TextEdit::new("z".repeat(64));
    over.set_carets(Caret::caret(2), [Caret::caret(60)]);
    over.insert("small");
    let prior = over.text.clone();
    let big = "Z".repeat(HISTORY_BYTES / 2 + 1024);
    over.insert(&big);
    assert_eq!(over.history_len(), (1, 0));
    assert!(over.history.unique_bytes() > HISTORY_BYTES);
    assert_history_bytes_exact(&over);
    let after = over.text.clone();
    over.undo();
    assert_eq!(over.text, prior);
    over.redo();
    assert_eq!(over.text, after);
    assert_history_bytes_exact(&over);
}
