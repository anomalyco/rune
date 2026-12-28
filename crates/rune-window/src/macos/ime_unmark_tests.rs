//! Cross-platform unit tests for macOS [`MacosIme`] `unmarkText` and `discard_marked_text`
//! state transitions.

#[cfg(all(target_os = "macos", feature = "macos"))]
use super::ime::{
    DiscardPhase, ImeState, InsertTextAction, MacosIme, MouseDownAction, UnmarkTextAction,
};
#[cfg(not(all(target_os = "macos", feature = "macos")))]
use crate::macos_ime::{
    DiscardPhase, ImeState, InsertTextAction, MacosIme, MouseDownAction, UnmarkTextAction,
};

#[test]
fn unmark_text_commits_active_marked_text_and_ignores_unmarked_calls() {
    let mut ime = MacosIme::default();

    // Unmarked call while disabled or ground is a no-op.
    assert_eq!(ime.unmark_text(false, ""), UnmarkTextAction::None);
    assert_eq!(ime.state(), ImeState::Disabled);

    assert!(ime.set_marked_text(true));
    assert_eq!(ime.state(), ImeState::Preedit);

    // Accepting active marked text outside keyDown:/mouseDown: clears preedit and commits.
    assert_eq!(ime.unmark_text(true, "にほ"), UnmarkTextAction::ClearAndCommit);
    assert_eq!(ime.state(), ImeState::Ground);

    // Second unmarkText with no marked text is ignored (no duplicate commit or preedit clear).
    assert_eq!(ime.unmark_text(false, ""), UnmarkTextAction::None);
    assert_eq!(ime.state(), ImeState::Ground);

    // Multiline dictation text commits cleanly; bare control text clears without committing.
    assert!(!ime.set_marked_text(true));
    assert_eq!(ime.unmark_text(true, "first\nsecond"), UnmarkTextAction::ClearAndCommit);
    assert_eq!(ime.state(), ImeState::Ground);

    assert!(!ime.set_marked_text(true));
    assert_eq!(ime.unmark_text(true, "\n"), UnmarkTextAction::ClearOnly);
    assert_eq!(ime.state(), ImeState::Ground);
}

#[test]
fn unmark_text_during_key_down_suppresses_confirm_key_and_forwards_follow_up_delimiter() {
    let mut ime = MacosIme::default();
    assert!(ime.set_marked_text(true));

    // Confirming composition via unmarkText during keyDown: suppresses the confirming key.
    let frame = ime.begin_key_down();
    assert_eq!(ime.unmark_text(true, "にほ"), UnmarkTextAction::ClearAndCommit);
    assert_eq!(ime.state(), ImeState::Committed);
    assert!(!ime.do_command_by_selector(false, true), "follow-up noop: must stay suppressed");
    assert!(!ime.finish_key_down(frame, true));
    assert_eq!(ime.state(), ImeState::Ground);

    // Follow-up printable delimiter insertText: in the same keyDown: still forwards the key.
    assert!(!ime.set_marked_text(true));
    let frame = ime.begin_key_down();
    assert_eq!(ime.unmark_text(true, "にほ"), UnmarkTextAction::ClearAndCommit);
    assert_eq!(ime.insert_text(false, " "), InsertTextAction::None);
    assert!(ime.finish_key_down(frame, true));
    assert_eq!(ime.state(), ImeState::Ground);
}

#[test]
fn unmark_text_during_mouse_down_commits_once_without_double_commit() {
    let mut ime = MacosIme::default();
    assert!(ime.set_marked_text(true));
    assert!(ime.begin_mouse_down(true));

    assert_eq!(ime.unmark_text(true, "にほ"), UnmarkTextAction::ClearAndCommit);
    assert_eq!(ime.finish_mouse_down(false, "にほ"), MouseDownAction::None);
    assert_eq!(ime.state(), ImeState::Ground);

    // Clearing marked text via empty setMarkedText: (without unmarkText/insertText:) still commits once.
    assert!(!ime.set_marked_text(true));
    assert!(ime.begin_mouse_down(true));
    assert!(!ime.set_marked_text(false));
    assert_eq!(ime.finish_mouse_down(false, "にほ"), MouseDownAction::CommitUnmarked);
    assert_eq!(ime.state(), ImeState::Ground);
}

#[test]
fn discard_marked_text_silences_reentrant_unmark_while_keeping_insert_text_commits() {
    let mut ime = MacosIme::default();
    assert!(ime.set_marked_text(true));
    assert_eq!(ime.state(), ImeState::Preedit);

    let prev = ime.begin_discard_marked_text();
    assert_eq!(prev, DiscardPhase::Idle);
    assert_eq!(ime.unmark_text(true, "にほ"), UnmarkTextAction::DiscardSilent);
    assert_eq!(ime.unmark_text(false, ""), UnmarkTextAction::None);
    ime.finish_discard_marked_text(prev);
    assert_eq!(ime.state(), ImeState::Ground);

    // An input method that answers `discardMarkedText` with `insertText:` still commits as on `dev`.
    assert!(!ime.set_marked_text(true));
    let prev = ime.begin_discard_marked_text();
    assert_eq!(ime.insert_text(true, "にほ"), InsertTextAction::CommitMarked);
    ime.finish_discard_marked_text(prev);
    assert_eq!(ime.state(), ImeState::Ground);
}
