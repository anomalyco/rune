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
