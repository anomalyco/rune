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