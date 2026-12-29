use super::*;

#[test]
fn drag_move_backward_and_forward_are_atomic_undo_steps() {
    let mut e = TextEdit::new("hello world");
    e.set_selection(6, 11);
    assert!(e.drag_selection_to(0, false));
    assert_eq!(e.text, "worldhello ");
    assert_eq!((e.anchor, e.focus), (0, 5));
    assert_eq!(e.selected(), "world");
    assert_eq!(e.history_len(), (1, 0));

    e.undo();
    assert_eq!(e.text, "hello world");
    assert_eq!((e.anchor, e.focus), (6, 11));
    assert_eq!(e.history_len(), (0, 1));

    e.redo();
    assert_eq!(e.text, "worldhello ");
    assert_eq!((e.anchor, e.focus), (0, 5));

    // Move forward to end.
    e.undo();
    e.set_selection(0, 5);
    assert!(e.drag_selection_to(e.text.len(), false));
    assert_eq!(e.text, " worldhello");
    assert_eq!((e.anchor, e.focus), (6, 11));
    assert_eq!(e.selected(), "hello");

    e.undo();
    assert_eq!(e.text, "hello world");
    assert_eq!((e.anchor, e.focus), (0, 5));
}

#[test]
fn drag_copy_preserves_source_and_records_single_undo() {
    let mut e = TextEdit::new("hello world");
    e.set_selection(6, 11);
    assert!(e.drag_selection_to(0, true));
    assert_eq!(e.text, "worldhello world");
    assert_eq!((e.anchor, e.focus), (0, 5));
    assert_eq!(e.selected(), "world");
    assert_eq!(e.history_len(), (1, 0));

    e.undo();
    assert_eq!(e.text, "hello world");
    assert_eq!((e.anchor, e.focus), (6, 11));
}

#[test]
fn drop_inside_own_selection_and_secure_field_are_clean_noops() {
    let mut e = TextEdit::new("hello world");
    e.set_selection(6, 11);
    for dst in 6..=11 {
        assert!(!e.drag_selection_to(dst, false));
        assert!(!e.drag_selection_to(dst, true));
    }
    assert_eq!(e.text, "hello world");
    assert_eq!((e.anchor, e.focus), (6, 11));
    assert_eq!(e.history_len(), (0, 0));

    let mut sec = TextEdit::new("secret password").secure();
    sec.set_selection(0, 6);
    assert!(sec.extract_drag_slice().is_none());
    assert!(!sec.drag_selection_to(15, false));
    assert!(!sec.drag_selection_to(15, true));
    assert_eq!(sec.text, "secret password");
}

#[test]
fn rich_drag_move_preserves_marks_pills_and_undo() {
    let mut e = TextEdit::new("hi ").rich();
    e.set_caret(3);
    e.insert_pill("u:1", "@ada");
    e.insert(" bold");
    e.set_selection(8, 12);
    e.toggle_mark(Mark::Bold);
    e.clear_history();

    // Select "@ada bold" (3..12) and move before "hi " (0).
    e.set_selection(3, 12);
    assert!(e.drag_selection_to(0, false));
    assert_eq!(e.text, "@ada boldhi ");
    assert_eq!((e.anchor, e.focus), (0, 9));
    let pills: Vec<_> = e.pills().collect();
    assert_eq!(pills, vec![(0..4, "u:1")]);
    assert!(e.marks().iter().any(|m| m.mark == Mark::Bold && m.start == 5 && m.end == 9));
    assert_eq!(e.history_len(), (1, 0));

    e.undo();
    assert_eq!(e.text, "hi @ada bold");
    assert_eq!((e.anchor, e.focus), (3, 12));
    let pills_after: Vec<_> = e.pills().collect();
    assert_eq!(pills_after, vec![(3..7, "u:1")]);
}

#[test]
fn insert_text_at_respects_single_line_and_selects_inserted_range() {
    let mut e = TextEdit::new("hello world");
    e.set_single_line(true);
    assert!(e.insert_text_at(6, "big\n"));
    assert_eq!(e.text, "hello bigworld");
    assert_eq!((e.anchor, e.focus), (6, 9));
    assert_eq!(e.history_len(), (1, 0));

    e.undo();
    assert_eq!(e.text, "hello world");
}

#[test]
fn single_line_plain_drag_joins_lines_with_space_and_matches_budget() {
    let mut dst = TextEdit::new("");
    dst.set_single_line(true);
    assert!(dst.insert_text_at(0, "12 Harbor Street\r\nBoston\n"));
    assert_eq!(dst.text, "12 Harbor Street Boston");
    assert_eq!((dst.anchor, dst.focus), (0, 23));

    let mut src = TextEdit::new("hi\nthere");
    src.set_selection(0, 8);
    let slice = src.extract_drag_slice().expect("plain multi-line slice");

    let mut tight = TextEdit::new("").with_input_budget(InputBudget::chars(7));
    tight.set_single_line(true);
    assert!(!tight.can_insert_full_drag_slice_at(0, &slice));

    let mut exact = TextEdit::new("").with_input_budget(InputBudget::chars(8));
    exact.set_single_line(true);
    assert!(exact.can_insert_full_drag_slice_at(0, &slice));
    assert_eq!(exact.insert_drag_slice_at(0, &slice), Some((0, 8)));
    assert_eq!(exact.text, "hi there");

    let mut secure = TextEdit::new("").secure();
    secure.set_single_line(true);
    assert!(secure.insert_text_at(0, "hi\nthere\n"));
    assert_eq!(secure.text, "hithere");
}

#[test]
fn drag_slice_full_fit_checks_budget_and_over_budget_same_field_move_is_noop() {
    let mut src = TextEdit::new("hello world");
    src.set_selection(6, 11);
    let slice = src.extract_drag_slice().expect("slice");

    let mut dst_partial = TextEdit::new("target box");
    dst_partial.set_max_len(Some(12)); // room for 2 chars only, not 5
    assert!(!dst_partial.can_insert_full_drag_slice_at(0, &slice));

    let mut dst_full = TextEdit::new("full");
    dst_full.set_max_len(Some(4));
    assert!(!dst_full.can_insert_full_drag_slice_at(0, &slice));

    let mut dst_exact = TextEdit::new("target box");
    dst_exact.set_max_len(Some(15));
    assert!(dst_exact.can_insert_full_drag_slice_at(0, &slice));

    let mut over = TextEdit::new("hello world");
    over.set_max_len(Some(5));
    over.set_selection(6, 11);
    assert!(!over.drag_selection_to(0, false));
    assert_eq!(over.text, "hello world");
    assert_eq!((over.anchor, over.focus), (6, 11));
}

#[test]
fn rich_drag_with_preceding_soft_break_does_not_underflow() {
    let mut e = TextEdit::from_parts("one\ntwo\nthree\nfour", vec![], vec![Block::Paragraph; 4])
        .with_soft_breaks(vec![1, 3]);
    e.clear_history();

    // Single-line selection after an earlier soft break (idx < line_a).
    e.set_selection(8, 13);
    let single = e.extract_drag_slice().expect("single-line slice");
    assert_eq!(single.plain(), "three");
    assert!(single.soft_breaks.is_empty());

    // Multi-line selection with both a preceding soft break (line 1) and an internal one (line 3).
    e.set_selection(8, 18);
    let multi = e.extract_drag_slice().expect("multi-line slice");
    assert_eq!(multi.plain(), "three\nfour");
    assert_eq!(multi.soft_breaks, vec![1]);

    assert!(e.drag_selection_to(0, false));
    assert_eq!(e.text, "three\nfourone\ntwo\n");
    assert_eq!((e.anchor, e.focus), (0, 10));
    assert_eq!(e.soft_breaks(), &[1, 2]);
    assert_eq!(e.history_len(), (1, 0));

    e.undo();
    assert_eq!(e.text, "one\ntwo\nthree\nfour");
    assert_eq!((e.anchor, e.focus), (8, 18));
    assert_eq!(e.soft_breaks(), &[1, 3]);
}

#[test]
fn stale_pill_direct_text_mutation_never_panics_in_read_only_drag_queries() {
    let mut src = TextEdit::new("ok").rich();
    src.set_selection(0, 2);
    let payload = src.extract_drag_slice().expect("slice");

    // Stale pill extending past truncated text and starting mid-UTF-8 after direct text mutation.
    let mut e = TextEdit::new("a ").rich().with_input_budget(InputBudget::chars(10));
    e.set_caret(2);
    e.insert_pill("p:1", "abcdef");
    e.text = "xé!".into();
    e.anchor = 0;
    e.focus = 99;
    assert_eq!(e.pill_around(2), None);
    assert_eq!(e.pill_around(3), None);
    assert!(!e.range_intersects_pill(0, 4));
    assert_eq!(e.snap_drop_offset(2), Some(1));
    assert_eq!(e.snap_drop_offset(99), Some(4));
    assert!(e.can_insert_full_drag_slice_at(2, &payload));
    assert!(e.can_insert_full_drag_slice_at(99, &payload));
    let extracted = e.extract_drag_slice().expect("clamped selection");
    assert_eq!(extracted.plain(), "xé!");
    assert!(extracted.marks.is_empty());

    // In-bounds stale pill whose end lands mid-UTF-8; tight budget exercises char-count slicing.
    let mut mid = TextEdit::new("").rich().with_input_budget(InputBudget::chars(5));
    mid.insert_pill("p:2", "ab");
    mid.text = "hé!".into();
    mid.anchor = 0;
    mid.focus = 1;
    assert_eq!(mid.pill_around(1), None);
    assert_eq!(mid.snap_drop_offset(1), Some(1));
    assert!(mid.can_insert_full_drag_slice_at(1, &payload));
    assert_eq!(mid.extract_drag_slice().expect("mid-utf8 pill ignored").plain(), "h");

    // Stale pill on valid char boundaries that now spans a newline.
    let mut nl = TextEdit::new("").rich().with_input_budget(InputBudget::chars(10));
    nl.insert_pill("p:3", "abcd");
    nl.text = "ab\ncd".into();
    nl.anchor = 1;
    nl.focus = 3;
    assert_eq!(nl.pill_around(2), None);
    assert!(!nl.range_intersects_pill(0, 5));
    assert_eq!(nl.snap_drop_offset(2), Some(2));
    assert!(nl.can_insert_full_drag_slice_at(2, &payload));
    let nl_slice = nl.extract_drag_slice().expect("newline-spanning pill ignored");
    assert_eq!(nl_slice.plain(), "b\n");
    assert!(nl_slice.marks.is_empty());

    // Stale concealed range past mutated text end clamps cleanly to UTF-8 boundaries.
    let mut c = TextEdit::new("a12345").with_concealed([1..6]).with_input_budget(InputBudget::chars(10));
    c.text = "hé!".into();
    assert_eq!(c.snap_drop_offset(2), Some(1));
    assert_eq!(c.snap_drop_offset(3), Some(4));
    assert!(c.can_insert_full_drag_slice_at(2, &payload));
    assert!(c.can_insert_full_drag_slice_at(99, &payload));
}

#[test]
fn budgeted_rich_drag_preserves_pills_and_marks_and_snaps_off_crlf_transforms_and_rules() {
    // Same-field move on a budgeted rich field preserves pills and marks when it fits in full.
    let mut e = TextEdit::new("hi ").rich().with_input_budget(InputBudget::chars(12));
    e.set_caret(3);
    e.insert_pill("u:1", "@ada");
    e.insert(" bold");
    e.set_selection(8, 12);
    e.toggle_mark(Mark::Bold);
    e.clear_history();

    e.set_selection(3, 12);
    assert!(e.drag_selection_to(0, false));
    assert_eq!(e.text, "@ada boldhi ");
    assert_eq!(e.pills().collect::<Vec<_>>(), vec![(0..4, "u:1")]);
    assert!(e.marks().iter().any(|m| m.mark == Mark::Bold && m.start == 5 && m.end == 9));

    // Single-line rich fit/insert accounts for `flatten_line` (`\n` -> `' '`).
    let mut multi_src = TextEdit::from_parts(
        "hi\n@ada",
        vec![MarkRange::new(0..2, Mark::Bold), MarkRange::new(3..7, Mark::Pill("u:2".into()))],
        vec![Block::Paragraph, Block::Bullet(0)],
    )
    .with_soft_breaks(vec![1]);
    multi_src.set_selection(0, 7);
    let multi_slice = multi_src.extract_drag_slice().expect("multi slice");

    let mut sl_tight = TextEdit::new("x").rich().with_input_budget(InputBudget::chars(7));
    sl_tight.set_single_line(true);
    assert!(!sl_tight.can_insert_full_drag_slice_at(1, &multi_slice));

    let mut sl_exact = TextEdit::new("x").rich().with_input_budget(InputBudget::chars(8));
    sl_exact.set_single_line(true);
    assert!(sl_exact.can_insert_full_drag_slice_at(1, &multi_slice));
    assert_eq!(sl_exact.insert_drag_slice_at(1, &multi_slice), Some((1, 8)));
    assert_eq!(sl_exact.text, "xhi @ada");
    assert_eq!(sl_exact.pills().collect::<Vec<_>>(), vec![(4..8, "u:2")]);
    assert!(sl_exact.marks().iter().any(|m| m.mark == Mark::Bold && m.start == 1 && m.end == 3));

    // Over-budget drop falls back to truncated plain insertion without retaining rich marks.
    let mut ml_over = TextEdit::new("ab").rich().with_input_budget(InputBudget::chars(5));
    assert!(!ml_over.can_insert_full_drag_slice_at(2, &multi_slice));
    assert_eq!(ml_over.insert_drag_slice_at(2, &multi_slice), Some((2, 5)));
    assert_eq!(ml_over.text, "abhi\n");
    assert!(ml_over.marks().is_empty());

    // Multi-line rich drop under budget preserves blocks, soft breaks, marks, and pills.
    let mut ml_ok = TextEdit::new("z").rich().with_input_budget(InputBudget::chars(8));
    assert!(ml_ok.can_insert_full_drag_slice_at(1, &multi_slice));
    assert_eq!(ml_ok.insert_drag_slice_at(1, &multi_slice), Some((1, 8)));
    assert_eq!(ml_ok.text, "zhi\n@ada");
    assert_eq!(ml_ok.blocks(), &[Block::Paragraph, Block::Bullet(0)]);
    assert_eq!(ml_ok.soft_breaks(), &[1]);
    assert_eq!(ml_ok.pills().collect::<Vec<_>>(), vec![(4..8, "u:2")]);
    assert!(ml_ok.marks().iter().any(|m| m.mark == Mark::Bold && m.start == 1 && m.end == 3));

    // Drop offsets snap off mid-CRLF, concealed/replacement transforms, pills, and rule lines.
    let mut crlf = TextEdit::new("a\r\nb");
    assert_eq!(crlf.snap_drop_offset(2), Some(1));
    assert!(crlf.insert_text_at(2, "X"));
    assert_eq!(crlf.text, "aX\r\nb");

    let xform = TextEdit::new("a***b1234c")
        .with_concealed([1..4])
        .with_replacements([(5..9, "R")]);
    assert_eq!(xform.snap_drop_offset(2), Some(1));
    assert_eq!(xform.snap_drop_offset(3), Some(4));
    assert_eq!(xform.snap_drop_offset(6), Some(5));
    assert_eq!(xform.snap_drop_offset(8), Some(9));

    let mut overlap = TextEdit::new("a123456b").rich();
    overlap.replace_with_pill(3..7, "p:x", "3456");
    overlap.set_concealed([1..5]);
    assert_eq!(overlap.snap_drop_offset(3), Some(1));
    assert_eq!(overlap.snap_drop_offset(5), Some(7));

    // Overlapping conceal `1..5` and pill `3..8` expand to the merged union `1..8` instead of
    // oscillating `3 -> 5 -> 3`.
    let mut osc = TextEdit::new("a1234567b").rich();
    osc.replace_with_pill(3..8, "p:y", "34567");
    osc.set_concealed([1..5]);
    assert_eq!(osc.snap_drop_offset(3), Some(1));
    assert_eq!(osc.snap_drop_offset(4), Some(1));
    assert_eq!(osc.snap_drop_offset(5), Some(8));
    assert!(osc.insert_text_at(3, "X"));
    assert_eq!(osc.text, "aX1234567b");
    assert_eq!(osc.pills().collect::<Vec<_>>(), vec![(4..9, "p:y")]);

    // A merged union ending or starting mid-CRLF absorbs the full `\r\n` pair instead of snapping
    // back inside the protected span.
    let mut crlf_overlap = TextEdit::new("abcdef\r\nz").rich();
    crlf_overlap.replace_with_pill(1..4, "p:z", "bcd");
    crlf_overlap.set_concealed([3..7]);
    assert_eq!(crlf_overlap.snap_drop_offset(4), Some(1));
    assert_eq!(crlf_overlap.snap_drop_offset(5), Some(8));
    assert_eq!(crlf_overlap.snap_drop_offset(7), Some(8));
    assert!(crlf_overlap.insert_text_at(5, "X"));
    assert_eq!(crlf_overlap.text, "abcdef\r\nXz");
    assert_eq!(crlf_overlap.pills().collect::<Vec<_>>(), vec![(1..4, "p:z")]);

    let mut crlf_lead = TextEdit::new("a\r\nbcdefg").rich();
    crlf_lead.replace_with_pill(5..8, "p:w", "def");
    crlf_lead.set_concealed([2..6]);
    assert_eq!(crlf_lead.snap_drop_offset(3), Some(1));

    let mut rule = TextEdit::from_parts(
        "ab\n\ncd",
        vec![],
        vec![Block::Paragraph, Block::Rule, Block::Paragraph],
    );
    assert_eq!(rule.snap_drop_offset(3), Some(4));
    assert!(rule.insert_text_at(3, "X"));
    assert_eq!(rule.text, "ab\n\nXcd");
    assert_eq!(rule.blocks(), &[Block::Paragraph, Block::Rule, Block::Paragraph]);

    let crlf_rule = TextEdit::from_parts("a\r\n", vec![], vec![Block::Paragraph, Block::Rule]);
    assert_eq!(crlf_rule.snap_drop_offset(3), Some(1));

    // Escaping a `Block::Rule` never lands inside a concealed span (including via CRLF fallback).
    let crlf_rule_conceal =
        TextEdit::from_parts("a\r\n", vec![], vec![Block::Paragraph, Block::Rule])
            .with_concealed([0..2]);
    assert_eq!(crlf_rule_conceal.snap_drop_offset(3), Some(0));

    let rule_conceal = TextEdit::from_parts(
        "a\n\nb",
        vec![],
        vec![Block::Paragraph, Block::Rule, Block::Paragraph],
    )
    .with_concealed([2..4]);
    assert_eq!(rule_conceal.snap_drop_offset(2), Some(4));

    let trapped_rules =
        TextEdit::from_parts("\na\n", vec![], vec![Block::Rule, Block::Paragraph, Block::Rule])
            .with_concealed([0..3]);
    assert_eq!(trapped_rules.snap_drop_offset(0), None);
    assert_eq!(trapped_rules.snap_drop_offset(3), None);

    // Documents where every line is `Block::Rule` reject drops cleanly without mutating rules.
    let mut solo_rule = TextEdit::from_parts("", vec![], vec![Block::Rule]);
    assert_eq!(solo_rule.snap_drop_offset(0), None);
    assert!(!solo_rule.insert_text_at(0, "X"));
    assert!(!solo_rule.can_insert_full_drag_slice_at(0, &multi_slice));
    assert_eq!(solo_rule.insert_drag_slice_at(0, &multi_slice), None);
    assert_eq!(solo_rule.text, "");
    assert_eq!(solo_rule.blocks(), &[Block::Rule]);

    let mut all_rules = TextEdit::from_parts("\n\n", vec![], vec![Block::Rule; 3]);
    all_rules.clear_history();
    all_rules.set_selection(0, 1);
    assert_eq!(all_rules.snap_drop_offset(0), None);
    assert_eq!(all_rules.snap_drop_offset(2), None);
    assert!(!all_rules.insert_text_at(1, "X"));
    assert!(!all_rules.drag_selection_to(2, false));
    assert!(!all_rules.drag_selection_to(2, true));
    assert_eq!(all_rules.text, "\n\n");
    assert_eq!(all_rules.blocks(), &[Block::Rule; 3]);
    assert_eq!(all_rules.history_len(), (0, 0));
}