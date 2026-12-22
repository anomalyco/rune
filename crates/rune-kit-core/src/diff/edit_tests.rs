//! Deterministic unit tests for the pure inline diff edit model (`diff::edit`).

use rune::{Ime, Mods};

use super::*;
use crate::diff::parse;

fn key(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn with(key: Key, f: impl FnOnce(&mut Mods)) -> KeyEvent {
    let mut mods = Mods::default();
    f(&mut mods);
    KeyEvent { key, mods }
}

fn editing(old: &str, new: &str, line: u32) -> Editing {
    Editing::new(0, &FileDiff::from_texts("a.rs", old, new), line, DiffOptions::new(), false).unwrap()
}

/// Types `s` at the caret, as the field does before notifying the edit model.
fn typed(e: &mut Editing, s: &str) -> bool {
    e.field.insert(s);
    e.sync()
}

#[test]
fn typing_rewrites_line_and_diff_follows() {
    let mut e = editing("one\ntwo\nthree\n", "one\ntwo\nthree\n", 2);
    assert_eq!(e.diff().hunks.len(), 0);
    e.field.set_caret(3);
    assert!(typed(&mut e, "!"));
    assert_eq!(e.text(), "one\ntwo!\nthree\n");
    let d = e.diff();
    assert_eq!((d.additions(), d.deletions()), (1, 1));
    // Re-syncing identical text is a no-op.
    assert!(!e.sync());
    // Initial baseline stays unchanged for cancel_edit().
    assert_eq!(e.initial_diff().text(Side::New), Some("one\ntwo\nthree\n"));
}

#[test]
fn return_breaks_keeping_indent_and_backspace_delete_join() {
    let mut e = editing("fn a() {\n    call(x, y);\n}\n", "fn a() {\n    call(x, y);\n}\n", 2);
    e.field.set_caret("    call(x,".len());
    assert_eq!(e.key(&key(Key::Enter)), Keyed::Changed);
    assert_eq!(e.text(), "fn a() {\n    call(x,\n    y);\n}\n");
    assert_eq!((e.line, e.field.focus), (3, 4));
    // Breaking inside leading indentation does not duplicate indentation.
    e.field.set_caret(2);
    assert_eq!(e.key(&key(Key::Enter)), Keyed::Changed);
    assert_eq!(e.text(), "fn a() {\n    call(x,\n  \n  y);\n}\n");
    assert_eq!((e.line, e.field.focus), (4, 0));
    // Backspace at start joins lines back.
    assert_eq!(e.key(&key(Key::Backspace)), Keyed::Changed);
    assert_eq!(e.text(), "fn a() {\n    call(x,\n    y);\n}\n");
    e.field.set_caret(0);
    assert_eq!(e.key(&key(Key::Backspace)), Keyed::Changed);
    assert_eq!(e.text(), "fn a() {\n    call(x,    y);\n}\n");
    assert_eq!((e.line, e.field.focus), (2, "    call(x,".len()));
    // Delete at end joins the next line.
    e.field.set_caret(e.field.text.len());
    assert_eq!(e.key(&key(Key::Delete)), Keyed::Changed);
    assert_eq!(e.text(), "fn a() {\n    call(x,    y);}\n");
}

#[test]
fn up_down_keep_goal_column_and_left_right_cross_lines() {
    let mut e = editing("abcdef\nab\nabcdef\n", "abcdef\nab\nabcdef\n", 1);
    e.field.set_caret(5);
    assert_eq!(e.key(&key(Key::Down)), Keyed::Moved);
    assert_eq!((e.line, e.field.focus), (2, 2));
    assert_eq!(e.key(&key(Key::Down)), Keyed::Moved);
    assert_eq!((e.line, e.field.focus), (3, 5));
    // Clamped vertical movement moves to line end / start.
    assert_eq!(e.key(&key(Key::Down)), Keyed::Kept);
    assert_eq!(e.field.focus, 6);
    assert_eq!(e.key(&with(Key::Up, |m| m.cmd = true)), Keyed::Moved);
    assert_eq!(e.line, 1);
    assert_eq!(e.key(&with(Key::End, |m| m.ctrl = true)), Keyed::Moved);
    assert_eq!(e.line, 3);
    assert_eq!(e.key(&with(Key::Home, |m| m.ctrl = true)), Keyed::Moved);
    assert_eq!(e.line, 1);
    e.field.set_caret(0);
    assert_eq!(e.key(&key(Key::Left)), Keyed::Pass);
    e.go(2, 0);
    assert_eq!(e.key(&key(Key::Left)), Keyed::Moved);
    assert_eq!((e.line, e.field.focus), (1, 6));
    assert_eq!(e.key(&key(Key::Right)), Keyed::Moved);
    assert_eq!((e.line, e.field.focus), (2, 0));
    // Shift/alt/ctrl arrows stay with the text field.
    assert_eq!(e.key(&with(Key::Down, |m| m.shift = true)), Keyed::Pass);
    e.field.set_caret(1);
    assert_eq!(e.key(&key(Key::Left)), Keyed::Pass);
}

#[test]
fn undo_coalesces_typing_per_line_and_redo_restores() {
    let mut e = editing("a\nb\n", "a\nb\n", 1);
    e.field.set_caret(1);
    assert!(typed(&mut e, "x"));
    assert!(typed(&mut e, "y"));
    e.field.set_caret(3);
    assert_eq!(e.key(&key(Key::Enter)), Keyed::Changed);
    assert!(typed(&mut e, "z"));
    assert_eq!(e.text(), "axy\nz\nb\n");

    let undo = with(Key::Command('z'), |m| m.cmd = true);
    assert_eq!(e.key(&undo), Keyed::Changed);
    assert_eq!(e.text(), "axy\n\nb\n");
    assert_eq!(e.key(&undo), Keyed::Changed);
    assert_eq!(e.text(), "axy\nb\n");
    assert_eq!(e.key(&undo), Keyed::Changed);
    assert_eq!(e.text(), "a\nb\n");
    assert_eq!(e.key(&undo), Keyed::Kept);

    let redo = with(Key::Command('z'), |m| (m.cmd, m.shift) = (true, true));
    assert_eq!(e.key(&redo), Keyed::Changed);
    assert_eq!(e.text(), "axy\nb\n");
}

#[test]
fn pasted_lines_and_tabs_split_and_preserve() {
    let mut e = editing("a\nb\n", "a\nb\n", 1);
    e.field.set_caret(1);
    assert!(!e.paste("one line"));
    assert!(e.paste("\t"));
    assert_eq!(e.text(), "a\t\nb\n");
    assert_eq!(e.key(&with(Key::Command('z'), |m| m.cmd = true)), Keyed::Changed);
    e.field.set_caret(1);
    assert!(e.paste("1\r\n2"));
    assert_eq!(e.text(), "a1\n2\nb\n");
    assert_eq!((e.line, e.field.focus), (2, 1));
    // A break inserted directly into the field (e.g. IME commit) also splits lines.
    e.field.set_single_line(false);
    e.field.insert("\nq");
    assert!(e.sync());
    assert_eq!(e.text(), "a1\n2\nq\nb\n");
    assert_eq!(e.line, 3);
}

#[test]
fn ime_composition_passes_keys_to_field() {
    let mut e = editing("abc\n", "abc\n", 1);
    e.field.ime(&Ime::Preedit("かん".into(), None, Vec::new()));
    assert!(e.field.is_composing());
    assert_eq!(e.key(&key(Key::Enter)), Keyed::Pass);
    assert_eq!(e.key(&key(Key::Escape)), Keyed::Pass);
    assert_eq!(e.key(&key(Key::Down)), Keyed::Pass);
    assert_eq!(e.key(&key(Key::Tab)), Keyed::Pass);
}

#[test]
fn crlf_missing_trailing_newline_and_empty_roundtrip() {
    let mut e = editing("x\r\ny", "x\r\ny", 2);
    assert!(typed(&mut e, "z"));
    assert_eq!(e.text(), "x\r\nzy");

    let mut e = editing("", "", 1);
    assert!(typed(&mut e, "new"));
    assert_eq!(e.text(), "new");
}

#[test]
fn tab_indents_in_file_step_and_shift_tab_outdents() {
    let mut e = editing("a\n  b\n    c\n", "a\n  b\n    c\n", 1);
    e.field.set_caret(0);
    assert_eq!(e.key(&key(Key::Tab)), Keyed::Changed);
    assert_eq!(e.text(), "  a\n  b\n    c\n");
    assert_eq!(e.key(&with(Key::Tab, |m| m.shift = true)), Keyed::Changed);
    assert_eq!(e.text(), "a\n  b\n    c\n");
    assert_eq!(e.key(&with(Key::Tab, |m| m.shift = true)), Keyed::Kept);

    // Tab-indented files insert tabs, and Shift-Tab strips up to 4 spaces on space-indented lines.
    let mut tabs = editing("\ta\n\tb\n    c\n", "\ta\n\tb\n    c\n", 3);
    assert_eq!(tabs.indent, "\t");
    assert_eq!(tabs.key(&with(Key::Tab, |m| m.shift = true)), Keyed::Changed);
    assert_eq!(tabs.text(), "\ta\n\tb\nc\n");
}

#[test]
fn click_column_and_multibyte_boundaries_stay_safe() {
    assert_eq!(byte_at_column("abc", -5.0), 0);
    assert_eq!(byte_at_column("abc", f32::NAN), 0);
    assert_eq!(byte_at_column("abc", 1.4), 1);
    assert_eq!(byte_at_column("abc", 1.6), 2);
    assert_eq!(byte_at_column("abc", 9.0), 3);
    // Tabs advance to four-column stops.
    assert_eq!(byte_at_column("\tx", 1.0), 0);
    assert_eq!(byte_at_column("\tx", 3.0), 1);
    assert_eq!(byte_at_column("\tx", 4.4), 1);
    // Multi-byte UTF-8 lines clamp to valid char boundaries.
    let mut e = editing("héllo🦀\n", "héllo🦀\n", 1);
    e.go(1, 2); // Inside 'é' (bytes 1..3)
    assert!(e.field.text.is_char_boundary(e.field.focus));
    e.place(1, 6.0);
    assert_eq!(e.field.focus, "héllo🦀".len());
}

#[test]
fn carry_preserves_edit_only_for_matching_text_and_updates_baseline() {
    let mut e = editing("a\n", "a\n", 1);
    assert!(typed(&mut e, "b"));
    let saved = FileDiff::from_texts("a.rs", "old2\n", "ba\n");
    let e = e.carry(3, &saved).expect("same text should carry");
    assert_eq!(e.file, 3);
    assert_eq!(e.initial_diff().text(Side::New), Some("ba\n"));
    assert_eq!(e.diff().text(Side::Old), Some("old2\n"));

    let moved_on = FileDiff::from_texts("a.rs", "old2\n", "c\n");
    assert!(e.carry(0, &moved_on).is_none());
}

#[test]
fn refuses_deleted_old_only_binary_and_patch_without_texts() {
    let deleted = FileDiff::between(Some("a.rs".into()), None, "x\n", "");
    assert!(!Editing::can_edit(&deleted));
    assert!(Editing::new(0, &deleted, 1, DiffOptions::new(), false).is_none());

    let emptied = FileDiff::from_texts("a.rs", "x\n", "");
    assert_eq!(emptied.sole_side(), Some(Side::Old));
    assert!(!Editing::can_edit(&emptied));

    let mut binary = FileDiff::from_texts("img.bin", "a", "b");
    binary.binary = true;
    assert!(!Editing::can_edit(&binary));

    let patch = parse("--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\n");
    assert!(!Editing::can_edit(&patch[0]));

    // Added files and renamed files with stored texts are editable, preserving metadata.
    let added = FileDiff::between(None, Some("new.rs".into()), "", "hi\n");
    assert!(Editing::can_edit(&added));

    let mut renamed = FileDiff::between(Some("old.rs".into()), Some("new.rs".into()), "a\n", "b\n");
    renamed.similarity = Some(90);
    renamed.old_mode = Some("100644".into());
    renamed.new_mode = Some("100755".into());
    let e = Editing::new(0, &renamed, 1, DiffOptions::new(), false).unwrap();
    let d = e.diff();
    assert_eq!(d.status, FileStatus::Renamed);
    assert_eq!(d.similarity, Some(90));
    assert_eq!(d.new_mode.as_deref(), Some("100755"));
}

#[test]
fn wrap_mode_syncs_field_single_line_and_place_byte_clamps() {
    let diff = FileDiff::from_texts("a.rs", "one\nhéllo🦀\n", "one\nhéllo🦀\n");
    let mut e = Editing::new(0, &diff, 1, DiffOptions::new(), true).unwrap();
    assert!(!e.field.is_single_line());

    // In wrap mode, Down lands at the start of the next row and Up lands at the end of the
    // preceding row so lower wrapped visual lines are never skipped.
    e.field.set_caret("one".len());
    assert_eq!(e.key(&key(Key::Down)), Keyed::Moved);
    assert_eq!((e.line, e.field.focus), (2, 0));
    assert!(!e.field.is_single_line(), "moving lines keeps wrap mode");
    assert_eq!(e.key(&key(Key::Up)), Keyed::Moved);
    assert_eq!((e.line, e.field.focus), (1, "one".len()));

    e.set_wrap(false);
    assert!(e.field.is_single_line());
    e.place_byte(2, 2); // Inside 'é' (bytes 1..3)
    assert_eq!(e.line, 2);
    assert_eq!(e.field.focus, 1);
    assert!(e.field.is_single_line());

    e.set_wrap(true);
    assert!(!e.field.is_single_line());
    e.place_byte(99, 999);
    assert_eq!(e.line, 2);
    assert_eq!(e.field.focus, "héllo🦀".len());
    assert!(!e.field.is_single_line());
}

#[test]
fn bare_cr_paste_and_sync_split_lines_cleanly_without_noop_undo_churn() {
    // A line containing a bare CR already stored in the file must not split or push undo on no-op sync.
    let mut same = editing("a\rb\n", "a\rb\n", 1);
    assert_eq!(same.field.text, "a\rb");
    assert_eq!(same.undo.len(), 0);
    assert!(!same.sync());
    assert_eq!(same.undo.len(), 0);
    assert_eq!(same.text(), "a\rb\n");

    // Once the field actually changes, sync splits bare CR, CRLF, and LF in one undo step.
    same.field.text = "a\rb\r\nc\nd".into();
    same.field.focus = 4; // Between '\r' (3) and '\n' (4) -> column 0 of line 3 ("c").
    assert!(same.sync());
    assert_eq!(same.undo.len(), 1);
    assert_eq!(same.text(), "a\nb\nc\nd\n");
    assert_eq!((same.line, same.field.focus), (3, 0));

    // Pasting mixed bare CR, CRLF, and LF breaks splits cleanly and places the caret after the paste.
    let mut e = editing("xy\n", "xy\n", 1);
    e.field.set_caret(1);
    assert!(e.paste("1\r2\r\n3\n4"));
    assert_eq!(e.text(), "x1\n2\n3\n4y\n");
    assert_eq!((e.line, e.field.focus), (4, 1));
    assert_eq!(e.undo.len(), 1);

    // Direct UTF-8 and break-boundary checks for `split_edit_breaks`.
    assert_eq!(split_edit_breaks("ab\r\ncd", 2), (vec!["ab".into(), "cd".into()], 0, 2));
    assert_eq!(split_edit_breaks("ab\r\ncd", 3), (vec!["ab".into(), "cd".into()], 1, 0));
    assert_eq!(split_edit_breaks("ab\r\ncd", 4), (vec!["ab".into(), "cd".into()], 1, 0));
    assert_eq!(split_edit_breaks("a\r\rb", 2), (vec!["a".into(), "".into(), "b".into()], 1, 0));
    assert_eq!(split_edit_breaks("a\r\rb", 3), (vec!["a".into(), "".into(), "b".into()], 2, 0));
    assert_eq!(split_edit_breaks("a\n\rb", 3), (vec!["a".into(), "".into(), "b".into()], 2, 0));
    assert_eq!(split_edit_breaks("é\r🦀", 1), (vec!["é".into(), "🦀".into()], 0, 0));
    assert_eq!(split_edit_breaks("é\r🦀", 5), (vec!["é".into(), "🦀".into()], 1, 0));
    assert_eq!(split_edit_breaks("é\r\n🦀", 3), (vec!["é".into(), "🦀".into()], 1, 0));
    assert_eq!(split_edit_breaks("é\r\n🦀", 99), (vec!["é".into(), "🦀".into()], 1, "🦀".len()));
}

#[test]
fn splice_delta_undo_shares_untouched_arcs_and_is_send_static() {
    fn assert_send<T: Send + 'static>() {}
    assert_send::<Editing>();

    let undo = with(Key::Command('z'), |m| m.cmd = true);
    let redo = with(Key::Command('z'), |m| (m.cmd, m.shift) = (true, true));

    let mut e = editing("keep0\n  target\nkeep2\nkeep3\n", "keep0\n  target\nkeep2\nkeep3\n", 2);
    let keep0 = Arc::clone(&e.lines[0]);
    let orig_target = Arc::clone(&e.lines[1]);
    let keep2 = Arc::clone(&e.lines[2]);
    let keep3 = Arc::clone(&e.lines[3]);

    // Coalesced single-line typing shares untouched lines and stays one undo step.
    e.field.set_caret("  target".len());
    assert!(typed(&mut e, "1"));
    assert!(typed(&mut e, "2"));
    assert_eq!(e.undo.len(), 1);
    assert!(Arc::ptr_eq(&e.lines[0], &keep0));
    assert!(Arc::ptr_eq(&e.lines[2], &keep2));
    assert!(Arc::ptr_eq(&e.lines[3], &keep3));
    let after_typing = Arc::clone(&e.lines[1]);

    // Multi-line paste immediately after coalesced typing starts a distinct undo step.
    assert!(e.paste("A\nB\nC"));
    assert_eq!(e.undo.len(), 2);
    assert_eq!(e.text(), "keep0\n  target12A\nB\nC\nkeep2\nkeep3\n");
    assert!(Arc::ptr_eq(&e.lines[0], &keep0));
    assert!(Arc::ptr_eq(&e.lines[4], &keep2));
    assert!(Arc::ptr_eq(&e.lines[5], &keep3));
    assert_eq!(e.key(&undo), Keyed::Changed);
    assert_eq!(e.text(), "keep0\n  target12\nkeep2\nkeep3\n");
    assert!(Arc::ptr_eq(&e.lines[1], &after_typing));
    assert_eq!(e.key(&undo), Keyed::Changed);
    assert_eq!(e.text(), "keep0\n  target\nkeep2\nkeep3\n");
    assert!(Arc::ptr_eq(&e.lines[1], &orig_target));
    assert_eq!(e.key(&redo), Keyed::Changed);
    assert!(Arc::ptr_eq(&e.lines[1], &after_typing));
    assert_eq!(e.key(&redo), Keyed::Changed);
    assert_eq!(e.text(), "keep0\n  target12A\nB\nC\nkeep2\nkeep3\n");
    assert_eq!(e.key(&undo), Keyed::Changed);
    assert_eq!(e.key(&undo), Keyed::Changed);

    // Enter, cross-line Backspace, cross-line Delete, Tab, and Shift-Tab all round-trip.
    e.place_byte(2, 4);
    assert_eq!(e.key(&key(Key::Enter)), Keyed::Changed);
    assert_eq!(e.text(), "keep0\n  ta\n  rget\nkeep2\nkeep3\n");
    assert!(Arc::ptr_eq(&e.lines[0], &keep0));
    assert!(Arc::ptr_eq(&e.lines[3], &keep2));

    e.place_byte(3, 0);
    assert_eq!(e.key(&key(Key::Backspace)), Keyed::Changed);
    assert_eq!(e.text(), "keep0\n  ta  rget\nkeep2\nkeep3\n");

    e.place_byte(2, e.lines[1].len());
    assert_eq!(e.key(&key(Key::Delete)), Keyed::Changed);
    assert_eq!(e.text(), "keep0\n  ta  rgetkeep2\nkeep3\n");
    assert!(Arc::ptr_eq(&e.lines[2], &keep3));

    e.place_byte(2, 0);
    assert_eq!(e.key(&key(Key::Tab)), Keyed::Changed);
    assert_eq!(e.text(), "keep0\n    ta  rgetkeep2\nkeep3\n");
    assert_eq!(e.key(&with(Key::Tab, |m| m.shift = true)), Keyed::Changed);
    assert_eq!(e.text(), "keep0\n  ta  rgetkeep2\nkeep3\n");

    let expected_undo = [
        "keep0\n    ta  rgetkeep2\nkeep3\n",
        "keep0\n  ta  rgetkeep2\nkeep3\n",
        "keep0\n  ta  rget\nkeep2\nkeep3\n",
        "keep0\n  ta\n  rget\nkeep2\nkeep3\n",
        "keep0\n  target\nkeep2\nkeep3\n",
    ];
    for want in expected_undo {
        assert_eq!(e.key(&undo), Keyed::Changed);
        assert_eq!(e.text(), want);
    }
    assert_eq!(e.key(&undo), Keyed::Kept);
    assert!(Arc::ptr_eq(&e.lines[0], &keep0));
    assert!(Arc::ptr_eq(&e.lines[1], &orig_target));
    assert!(Arc::ptr_eq(&e.lines[2], &keep2));
    assert!(Arc::ptr_eq(&e.lines[3], &keep3));

    for want in expected_undo.iter().rev().skip(1) {
        assert_eq!(e.key(&redo), Keyed::Changed);
        assert_eq!(e.text(), *want);
    }
    assert_eq!(e.key(&redo), Keyed::Changed);
    assert_eq!(e.text(), "keep0\n  ta  rgetkeep2\nkeep3\n");
    assert_eq!(e.key(&redo), Keyed::Kept);
}

#[test]
fn splice_delta_undo_cap_preserves_exact_tail_across_variable_splices() {
    let undo = with(Key::Command('z'), |m| m.cmd = true);
    let redo = with(Key::Command('z'), |m| (m.cmd, m.shift) = (true, true));
    let mut e = editing("head\nmid\ntail\n", "head\nmid\ntail\n", 2);
    let head = Arc::clone(&e.lines[0]);
    let tail = Arc::clone(&e.lines[2]);
    let extra = 25usize;
    let total = UNDO + extra;
    let mut history = Vec::with_capacity(total + 1);
    history.push(e.text());
    for k in 0..total {
        match k % 3 {
            0 => {
                e.place_byte(2, 0);
                assert_eq!(e.key(&key(Key::Enter)), Keyed::Changed);
            }
            1 => {
                e.place_byte(3, 0);
                assert_eq!(e.key(&key(Key::Backspace)), Keyed::Changed);
            }
            _ => {
                e.place_byte(2, 0);
                assert!(typed(&mut e, "x"));
            }
        }
        history.push(e.text());
    }
    assert_eq!(e.undo.len(), UNDO);
    assert!(Arc::ptr_eq(&e.lines[0], &head));
    assert!(Arc::ptr_eq(e.lines.last().unwrap(), &tail));

    for step in 1..=UNDO {
        assert_eq!(e.key(&undo), Keyed::Changed);
        assert_eq!(e.text(), history[total - step]);
    }
    assert_eq!(e.key(&undo), Keyed::Kept);
    assert_eq!(e.text(), history[extra]);

    for step in 1..=UNDO {
        assert_eq!(e.key(&redo), Keyed::Changed);
        assert_eq!(e.text(), history[extra + step]);
    }
    assert_eq!(e.key(&redo), Keyed::Kept);
    assert!(Arc::ptr_eq(&e.lines[0], &head));
    assert!(Arc::ptr_eq(e.lines.last().unwrap(), &tail));
}
