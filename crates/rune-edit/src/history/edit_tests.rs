use crate::TextEdit;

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
