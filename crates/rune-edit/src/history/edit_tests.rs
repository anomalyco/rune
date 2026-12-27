use crate::{Key, KeyEvent, Mods, TextEdit};

#[test]
fn max_history_steps_and_capacity_match_undo_cap() {
    const CAP: usize = TextEdit::MAX_HISTORY_STEPS;
    assert_eq!(CAP, 128);

    let mut edit = TextEdit::default();
    assert_eq!(edit.history_capacity(), TextEdit::MAX_HISTORY_STEPS);
    assert_eq!(edit.history_len(), (0, 0));

    for _ in 0..TextEdit::MAX_HISTORY_STEPS + 10 {
        edit.insert("a");
    }
    assert_eq!(edit.history_len().0, TextEdit::MAX_HISTORY_STEPS);
    assert_eq!(edit.history_len().0, edit.history_capacity());
    assert_eq!(edit.history_len().1, 0);

    edit.undo();
    assert_eq!(edit.history_len(), (TextEdit::MAX_HISTORY_STEPS - 1, 1));
    assert_eq!(edit.history_capacity(), TextEdit::MAX_HISTORY_STEPS);
}

#[test]
fn history_group_id_tracks_new_steps_past_trim_and_stays_flat_on_coalesce() {
    let mut edit = TextEdit::new("");
    edit.focused = true;
    assert_eq!(edit.history_group_id(), 0);

    let type_str = |e: &mut TextEdit, s: &str| {
        e.key(&KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }, None);
    };
    type_str(&mut edit, "a");
    let first = edit.history_group_id();
    assert_eq!(first, 1);
    type_str(&mut edit, "b");
    assert_eq!(edit.history_group_id(), first, "coalesced typing keeps the same group id");
    assert_eq!(edit.history_len(), (1, 0));

    for i in 0..TextEdit::MAX_HISTORY_STEPS + 4 {
        let prev = edit.history_group_id();
        edit.break_history_group();
        edit.insert(if i % 2 == 0 { "x" } else { "y" });
        assert_eq!(edit.history_group_id(), prev + 1);
    }
    assert_eq!(edit.history_len(), (TextEdit::MAX_HISTORY_STEPS, 0));

    let before_undo = edit.history_group_id();
    edit.undo();
    assert_eq!(edit.history_group_id(), before_undo);
    edit.insert("z");
    assert_eq!(edit.history_group_id(), before_undo + 1);

    let before_replace = edit.history_group_id();
    edit.text = "external".to_owned();
    edit.set_caret(8);
    edit.insert("!");
    assert_eq!(edit.history_len(), (1, 0));
    assert_eq!(edit.history_group_id(), before_replace + 1);

    edit.clear_history();
    assert_eq!(edit.history_group_id(), 0);
}

mod disjoint_hunk_tests {
    use super::super::{Change, HISTORY_BYTES};
    use crate::{Block, Key, KeyEvent, Mark, MarkRange, Mods, TextEdit};

    fn typed(e: &mut TextEdit, s: &str) {
        e.key(&KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }, None);
    }

    fn assert_history_bytes_consistent(e: &TextEdit) {
        let expected: usize =
            e.history.undo.iter().chain(e.history.redo.iter()).map(Change::bytes).sum();
        assert_eq!(e.history.bytes, expected);
    }

    #[test]
    fn distant_amend_keeps_prior_undo_step_and_tiny_footprint() {
        let n = 10 * 1024 * 1024;
        let orig = String::from_utf8(vec![b'a'; n]).expect("ascii");
        let mut e = TextEdit::new(orig.clone());
        e.set_selection(0, 1);
        e.insert("Y");
        e.break_history_group();
        let prior = e.text.clone();

        let at = n - 3;
        e.set_selection(at, at + 1);
        e.insert("X");
        assert_eq!(e.history_len(), (2, 0));

        let mut next = e.text.clone();
        next.replace_range(2..3, "B");
        e.amend_text(next);
        let edited = e.text.clone();

        assert_eq!(e.history_len(), (2, 0));
        assert!(
            e.history.unique_bytes() < 1024,
            "expected disjoint hunks to stay tiny, got {} bytes",
            e.history.unique_bytes()
        );
        assert_eq!(e.history.undo.back().expect("newest step").extra.len(), 1);
        assert_history_bytes_consistent(&e);
        assert_eq!(&edited[at..at + 1], "X");
        assert_eq!(&edited[2..3], "B");

        let rev0 = e.content_revision();
        e.undo();
        assert!(e.text == prior, "first undo must restore prior text");
        assert_eq!(e.content_revision(), rev0 + 1);
        assert_eq!(e.last_edit(), None);

        e.undo();
        assert!(e.text == orig, "second undo must restore original text");

        e.redo();
        assert!(e.text == prior, "first redo must restore prior text");

        let rev1 = e.content_revision();
        e.redo();
        assert!(e.text == edited, "second redo must restore amended text");
        assert_eq!(e.content_revision(), rev1 + 1);
        assert_eq!(e.last_edit(), None);
        assert_history_bytes_consistent(&e);
    }

    #[test]
    fn typing_after_distant_amend_coalesces_without_copying_gap() {
        let n = 2 * HISTORY_BYTES;
        let orig = String::from_utf8(vec![b'a'; n]).expect("ascii");
        let mut e = TextEdit::new(orig.clone());
        e.set_selection(0, 1);
        e.insert("Y");
        e.break_history_group();
        let prior = e.text.clone();

        e.set_caret(n);
        typed(&mut e, "X");
        let mut next = e.text.clone();
        next.replace_range(2..3, "B");
        e.amend_text(next);
        typed(&mut e, "y");
        typed(&mut e, "z");
        let edited = e.text.clone();

        assert_eq!(e.history_len(), (2, 0));
        assert!(
            e.history.unique_bytes() < 1024,
            "continued typing must not copy the gap, got {} bytes",
            e.history.unique_bytes()
        );
        assert_eq!(&edited[2..3], "B");
        assert!(edited.ends_with("Xyz"));
        assert_history_bytes_consistent(&e);

        e.undo();
        assert!(e.text == prior, "undo must revert both the amend and coalesced typing");
        e.undo();
        assert!(e.text == orig, "second undo must restore original text");
        e.redo();
        assert!(e.text == prior);
        e.redo();
        assert!(e.text == edited);
    }

    #[test]
    fn join_parts_reads_only_local_cluster_span() {
        let n = HISTORY_BYTES + 16;
        let mut e = TextEdit::new(String::from_utf8(vec![b'a'; n]).expect("ascii"));
        e.set_selection(1_000_000, 1_000_001);
        e.insert("X");
        let mut next = e.text.clone();
        next.replace_range(2..3, "B");
        e.amend_text(next);

        let mut c = e.history.undo.back().expect("step").clone();
        let len = c.lens[1];

        c.join_parts(500_000, "a", "M", len, &[], |_, _| -> &'static str {
            panic!("strictly disjoint join must not read untouched gap")
        });
        assert_eq!(c.extra.len(), 2);

        let mut calls = Vec::new();
        c.join_parts(2, "B", "BB", len + 1, &[], |s, end| {
            calls.push((s, end));
            "B"
        });
        c.join_parts(1_000_001, "X", "XY", len + 2, &[], |s, end| {
            calls.push((s, end));
            "X"
        });
        c.join_parts(1_000_003, "", "Z", len + 3, &[], |s, end| {
            calls.push((s, end));
            "XY"
        });
        assert_eq!(calls, vec![(2, 3), (1_000_001, 1_000_002), (1_000_001, 1_000_003)]);
        assert_eq!(c.extra.len(), 2);
    }

    #[test]
    fn disjoint_hunks_overlap_adjacent_merge_and_cancel() {
        // Overlap, adjacent merge, and bridging two disjoint hunks into one.
        let mut e = TextEdit::new("abcdefghij");
        e.set_selection(8, 9);
        e.insert("I");
        e.amend_text("abCdefghIj");
        assert_eq!(e.history.undo.back().expect("step").extra.len(), 1);
        e.amend_text("abXdefghIj");
        assert_eq!(e.history.undo.back().expect("step").extra.len(), 1);
        e.amend_text("aBXdefghIj");
        assert_eq!(e.history.undo.back().expect("step").extra.len(), 1);
        e.amend_text("aBXDEFGHIj");
        assert!(e.history.undo.back().expect("step").extra.is_empty());
        assert_history_bytes_consistent(&e);
        e.undo();
        assert_eq!(e.text, "abcdefghij");
        e.redo();
        assert_eq!(e.text, "aBXDEFGHIj");

        // Partial and full cancellation, including length-changing hunks.
        let mut c = TextEdit::new("0123456789");
        c.set_selection(9, 10);
        c.insert("X");
        c.amend_text("01B345678X");
        assert_eq!(c.history.undo.back().expect("step").extra.len(), 1);
        c.amend_text("012345678X");
        assert_eq!(c.history_len(), (1, 0));
        assert!(c.history.undo.back().expect("step").extra.is_empty());
        c.amend_text("01BBB345678X");
        assert_eq!(c.history.undo.back().expect("step").extra.len(), 1);
        c.amend_text("01BBB3456789");
        assert_eq!(c.history_len(), (1, 0));
        assert!(c.history.undo.back().expect("step").extra.is_empty());
        assert_history_bytes_consistent(&c);
        c.amend_text("0123456789");
        assert_eq!(c.history_len(), (0, 0));
        assert_history_bytes_consistent(&c);

        // Pure deletions followed by re-insertion cancellation.
        let mut d = TextEdit::new("0123456789");
        d.set_selection(8, 10);
        d.insert("");
        d.amend_text("014567");
        assert_eq!(d.history.undo.back().expect("step").extra.len(), 1);
        d.undo();
        assert_eq!(d.text, "0123456789");
        d.redo();
        assert_eq!(d.text, "014567");
        d.amend_text("01234567");
        assert!(d.history.undo.back().expect("step").extra.is_empty());
        d.amend_text("0123456789");
        assert_eq!(d.history_len(), (0, 0));

        // Cancelling both hunks at once removes the undo step.
        let mut both = TextEdit::new("0123456789");
        both.set_selection(9, 10);
        both.insert("X");
        both.amend_text("01B345678X");
        both.amend_text("0123456789");
        assert_eq!(both.history_len(), (0, 0));
        assert_history_bytes_consistent(&both);
    }

    #[test]
    fn shift_cancelling_disjoint_amend_leaves_no_phantom_undo_step() {
        // Delete first `'a'` and amend back to `"aaaa"` produces disjoint hunks that restore the
        // original document and must cancel without leaving a phantom undo step.
        let mut e = TextEdit::new("aaaa");
        e.set_selection(0, 1);
        e.insert("");
        assert_eq!(e.text, "aaa");
        e.amend_text("aaaa");
        assert_eq!(e.text, "aaaa");
        assert_eq!(e.history_len(), (0, 0));
        assert_history_bytes_consistent(&e);

        // Reverse direction (insert at start, remove at end via amend) cancels the same way.
        let mut ins = TextEdit::new("aaaa");
        ins.set_caret(0);
        ins.insert("a");
        ins.amend_text("aaaa");
        assert_eq!(ins.text, "aaaa");
        assert_eq!(ins.history_len(), (0, 0));
        assert_history_bytes_consistent(&ins);

        // Periodic multi-byte UTF-8 and non-empty outer prefix/suffix also cancel cleanly.
        let mut utf8 = TextEdit::new("ZéxéxZ");
        utf8.set_selection(1, 4);
        utf8.insert("");
        utf8.amend_text("ZéxéxZ");
        assert_eq!(utf8.text, "ZéxéxZ");
        assert_eq!(utf8.history_len(), (0, 0));
        assert_history_bytes_consistent(&utf8);

        // A late distinct byte still keeps the disjoint step rather than falsely cancelling.
        let late_orig = format!("{}ba", "a".repeat(256));
        let mut late = TextEdit::new(late_orig.clone());
        late.set_selection(0, 1);
        late.insert("");
        let mut late_next = late.text.clone();
        late_next.push('a');
        late.amend_text(late_next);
        assert_eq!(late.history_len(), (1, 0));
        assert_eq!(late.history.undo.back().expect("step").extra.len(), 1);
        late.undo();
        assert_eq!(late.text, late_orig);

        // 10 MiB `'a'` buffer with a distinct byte keeps tiny disjoint hunks and stops on the
        // first mismatch without touching the rest of the gap.
        let n = 10 * 1024 * 1024;
        let mut bytes = vec![b'a'; n];
        bytes[16] = b'b';
        let orig = String::from_utf8(bytes).expect("ascii");
        let mut big = TextEdit::new(orig.clone());
        big.set_selection(0, 1);
        big.insert("");
        let mut next = big.text.clone();
        next.push('a');
        big.amend_text(next);
        let edited = big.text.clone();
        assert_eq!(big.history_len(), (1, 0));
        assert_eq!(big.history.undo.back().expect("step").extra.len(), 1);
        assert!(
            big.history.unique_bytes() < 1024,
            "expected disjoint hunks to stay tiny, got {} bytes",
            big.history.unique_bytes()
        );
        assert_history_bytes_consistent(&big);
        big.undo();
        assert!(big.text == orig, "undo must restore original 10 MiB text");
        big.redo();
        assert!(big.text == edited, "redo must restore amended 10 MiB text");
    }

    #[test]
    fn disjoint_hunks_multibyte_utf8_round_trip() {
        let mut e = TextEdit::new("éa中b😀");
        e.set_selection(7, 11);
        e.insert("ñ");
        e.amend_text("漢字a中bñ");
        e.amend_text("漢字a中b🦀");
        assert_eq!(e.history_len(), (1, 0));
        assert_eq!(e.history.undo.back().expect("step").extra.len(), 1);
        e.undo();
        assert_eq!(e.text, "éa中b😀");
        e.redo();
        assert_eq!(e.text, "漢字a中b🦀");

        // Characters sharing a leading UTF-8 byte (`0xC3`) stay on char boundaries.
        let mut shared_lead = TextEdit::new("éxè");
        shared_lead.set_selection(3, 5);
        shared_lead.insert("é");
        shared_lead.amend_text("èxé");
        assert_eq!(shared_lead.history.undo.back().expect("step").extra.len(), 1);
        shared_lead.undo();
        assert_eq!(shared_lead.text, "éxè");
        shared_lead.redo();
        assert_eq!(shared_lead.text, "èxé");
    }

    #[test]
    fn disjoint_hunks_restore_selection_marks_blocks_and_display_transforms() {
        let orig = "a [hide] mid [rep] z\nline2";
        let orig_marks = vec![MarkRange { start: 9, end: 12, mark: Mark::Bold }];
        let orig_blocks = vec![Block::Paragraph, Block::Quote];
        let mut e = TextEdit::from_parts(orig, orig_marks.clone(), orig_blocks.clone())
            .with_concealed([2..8])
            .with_replacements([(13..18, "R")]);

        e.set_selection(19, 20);
        e.insert("Z\nZ");
        e.amend_text("AAA\n [hide] mid [rep] Z\nZ\nline2");

        let after_marks = [MarkRange { start: 12, end: 15, mark: Mark::Bold }];
        let after_blocks = [Block::Paragraph, Block::Paragraph, Block::Paragraph, Block::Quote];
        assert_eq!(e.history.undo.back().expect("step").extra.len(), 1);
        assert_eq!(e.range(), (25, 25));
        assert_eq!(e.marks(), after_marks.as_slice());
        assert_eq!(e.blocks(), after_blocks.as_slice());
        assert_eq!(e.concealed(), &[5..11]);
        assert_eq!(e.replacements(), &[(16..21, "R".to_owned())]);

        e.undo();
        assert_eq!(e.text, orig);
        assert_eq!(e.range(), (19, 20));
        assert_eq!(e.marks(), orig_marks.as_slice());
        assert_eq!(e.blocks(), orig_blocks.as_slice());
        assert_eq!(e.concealed(), &[2..8]);
        assert_eq!(e.replacements(), &[(13..18, "R".to_owned())]);

        e.redo();
        assert_eq!(e.text, "AAA\n [hide] mid [rep] Z\nZ\nline2");
        assert_eq!(e.range(), (25, 25));
        assert_eq!(e.marks(), after_marks.as_slice());
        assert_eq!(e.blocks(), after_blocks.as_slice());
        assert_eq!(e.concealed(), &[5..11]);
        assert_eq!(e.replacements(), &[(16..21, "R".to_owned())]);
    }

    #[cfg(feature = "json")]
    #[test]
    fn history_json_round_trips_multi_hunk_and_keeps_single_hunk_shape() {
        let mut single = TextEdit::new("hello");
        single.set_caret(5);
        single.insert("!");
        let single_json = single.history_json(8, 1 << 20).expect("single json");
        let single_step = &single_json["undo"][0];
        assert!(single_step.is_object(), "step object");
        assert!(single_step.get("h").is_none());
        assert!(single_step.get("at").is_some());
        assert!(single_step.get("r").is_some());
        assert!(single_step.get("i").is_some());

        let orig = "a [hide] mid [rep] z\nline2";
        let orig_marks = vec![MarkRange { start: 9, end: 12, mark: Mark::Bold }];
        let orig_blocks = vec![Block::Paragraph, Block::Quote];
        let mut e = TextEdit::from_parts(orig, orig_marks.clone(), orig_blocks.clone())
            .with_concealed([2..8])
            .with_replacements([(13..18, "R")]);
        e.set_selection(19, 20);
        e.insert("Z\nZ");
        e.amend_text("AAA\n [hide] mid [rep] Z\nZ\nline2");

        let after = e.text.clone();
        let after_marks = e.marks().to_vec();
        let after_blocks = e.blocks().to_vec();
        let undo_json = e.history_json(8, 1 << 20).expect("multi-hunk json");
        let step_obj = &undo_json["undo"][0];
        assert!(step_obj.is_object(), "step object");
        assert!(step_obj.get("at").is_none());
        assert_eq!(step_obj["h"].as_array().expect("hunks").len(), 2);

        let mut restored =
            TextEdit::from_parts(after.clone(), after_marks.clone(), after_blocks.clone())
                .with_concealed([5..11])
                .with_replacements([(16..21, "R")]);
        assert!(restored.restore_history_json(&undo_json));
        assert!(restored.history.undo[0].shifts.is_empty());
        restored.undo();
        assert_eq!(restored.text, orig);
        assert_eq!(restored.range(), (19, 20));
        assert_eq!(restored.marks(), orig_marks.as_slice());
        assert_eq!(restored.blocks(), orig_blocks.as_slice());
        assert_eq!(restored.concealed(), &[2..8]);
        assert_eq!(restored.replacements(), &[(13..18, "R".to_owned())]);
        restored.redo();
        assert_eq!(restored.text, after);
        assert_eq!(restored.concealed(), &[5..11]);
        assert_eq!(restored.replacements(), &[(16..21, "R".to_owned())]);

        // Round-trip when the multi-hunk step sits on the redo stack.
        e.undo();
        let redo_json = e.history_json(8, 1 << 20).expect("redo json");
        assert_eq!(redo_json["redo"][0]["h"].as_array().expect("hunks").len(), 2);
        let mut from_redo = TextEdit::from_parts(orig, orig_marks, orig_blocks)
            .with_concealed([2..8])
            .with_replacements([(13..18, "R")]);
        assert!(from_redo.restore_history_json(&redo_json));
        from_redo.redo();
        assert_eq!(from_redo.text, after);
        assert_eq!(from_redo.marks(), after_marks.as_slice());
        assert_eq!(from_redo.blocks(), after_blocks.as_slice());
        assert_eq!(from_redo.concealed(), &[5..11]);
        assert_eq!(from_redo.replacements(), &[(16..21, "R".to_owned())]);
    }

    #[cfg(feature = "json")]
    #[test]
    fn history_json_rejects_malformed_hunks() {
        use rune_json::json;

        let mut e = TextEdit::new("abcdef");
        e.set_selection(4, 5);
        e.insert("E");
        e.amend_text("AbcdEf");
        let base = e.history_json(8, 1 << 20).expect("json");

        let bad_hunks = [
            json!([]),
            json!(null),
            json!("bad"),
            json!([[0, "a"], [4, "e", "E"]]),
            json!([[0, "a", "A", 1], [4, "e", "E"]]),
            json!([[0, "a", "a"], [4, "e", "E"]]),
            json!([[0, "a", "A"], [0, "a", "A"]]),
            json!([[4, "e", "E"], [0, "a", "A"]]),
            json!([[0, "abc", "Abc"], [2, "cde", "cdE"]]),
            json!([[0, "ab", "Ab"], [2, "cde", "cdE"]]),
            json!([[0, "a", "A"], [10, "e", "E"]]),
            json!([[0, "a", "A"], [u64::MAX, "e", "E"]]),
            json!([[0, "a", "AA"], [4, "e", "E"]]),
            json!([[0, "a", "Z"], [4, "e", "E"]]),
            json!([[-1, "a", "A"], [4, "e", "E"]]),
        ];
        for h in bad_hunks {
            let mut v = base.clone();
            assert!(v["undo"][0].is_object(), "obj");
            v["undo"][0]["h"] = h.clone();
            let mut target = TextEdit::new("AbcdEf");
            assert!(!target.restore_history_json(&v), "must reject malformed h={h}");
            assert_eq!(target.history_len(), (0, 0));
        }

        // Mixed `"h"` and single-hunk `"at"` keys.
        let mut mixed = base.clone();
        assert!(mixed["undo"][0].is_object(), "obj");
        mixed["undo"][0]["at"] = json!(0);
        let mut target = TextEdit::new("AbcdEf");
        assert!(!target.restore_history_json(&mixed));
        assert_eq!(target.history_len(), (0, 0));

        // Mismatched `"al"`.
        let mut bad_len = base;
        assert!(bad_len["undo"][0].is_object(), "obj");
        bad_len["undo"][0]["al"] = json!(7);
        let mut target = TextEdit::new("AbcdEf");
        assert!(!target.restore_history_json(&bad_len));
        assert_eq!(target.history_len(), (0, 0));

        // Mid-UTF-8 char boundary offset.
        let mut utf8 = TextEdit::new("éxè");
        utf8.set_selection(3, 5);
        utf8.insert("é");
        utf8.amend_text("èxé");
        let mut utf8_json = utf8.history_json(8, 1 << 20).expect("utf8 json");
        assert!(utf8_json["undo"][0].is_object(), "obj");
        utf8_json["undo"][0]["h"] = json!([[1, "x", "y"], [3, "è", "é"]]);
        let mut target = TextEdit::new("èxé");
        assert!(!target.restore_history_json(&utf8_json));
        assert_eq!(target.history_len(), (0, 0));
    }

    #[test]
    fn oversized_single_edit_still_survives_history_trim() {
        let mut e = TextEdit::new("hello");
        e.set_caret(5);
        e.insert("!");
        e.set_caret(6);
        e.insert(&"z".repeat(HISTORY_BYTES + 1024));
        assert_eq!(e.history_len(), (1, 0));
        assert!(e.history.unique_bytes() > HISTORY_BYTES);
        assert_history_bytes_consistent(&e);
        e.undo();
        assert_eq!(e.text, "hello!");
        e.redo();
        assert_eq!(e.text.len(), 6 + HISTORY_BYTES + 1024);
    }
}
