//! Unit tests for macOS [`MacosIme`] purpose handling and auto-repeat IME routing.

use super::ime::{ImeState, InsertTextAction, MacosIme};
use crate::window::ImePurpose;

#[test]
fn terminal_routes_initial_press_and_bypasses_unmarked_repeat() {
    let mut ime = MacosIme::default();
    ime.set_purpose(ImePurpose::Terminal);

    // Initial keyDown routes through IME so CJK and dead keys still work.
    assert!(ime.should_route_key_down_to_ime(true, false, false));

    // Unmarked repeat bypasses IME in both Disabled and Ground states and forwards KeyboardInput.
    assert!(!ime.should_route_key_down_to_ime(true, true, false));
    let frame = ime.begin_key_down();
    assert!(ime.finish_key_down(frame, false));

    assert!(ime.set_marked_text(false));
    assert_eq!(ime.state(), ImeState::Ground);
    assert!(!ime.should_route_key_down_to_ime(true, true, false));
}

#[test]
fn terminal_routes_repeat_while_marked_text_or_composition_is_active() {
    let mut ime = MacosIme::default();
    ime.set_purpose(ImePurpose::Terminal);

    assert!(ime.set_marked_text(true));
    assert_eq!(ime.state(), ImeState::Preedit);
    assert!(ime.should_route_key_down_to_ime(true, true, true));
    assert!(ime.should_route_key_down_to_ime(true, true, false));

    // If doCommandBySelector: resets state to Ground while marked text remains, keep routing.
    let frame = ime.begin_key_down();
    assert!(ime.do_command_by_selector(true, false));
    assert_eq!(ime.state(), ImeState::Ground);
    assert!(ime.should_route_key_down_to_ime(true, true, true));
    assert!(ime.finish_key_down(frame, true));

    // Nested repeat while state is Committed (before outer finish_key_down) also stays routed.
    assert!(!ime.set_marked_text(true));
    let outer = ime.begin_key_down();
    assert_eq!(ime.insert_text(true, "あ"), InsertTextAction::CommitMarked);
    assert_eq!(ime.state(), ImeState::Committed);
    assert!(ime.should_route_key_down_to_ime(true, true, false));
    assert!(!ime.finish_key_down(outer, true));
}

#[test]
fn disable_preserves_terminal_purpose_across_blur_and_input_source_change() {
    let mut ime = MacosIme::default();
    ime.set_purpose(ImePurpose::Terminal);
    assert!(ime.set_marked_text(false));

    assert!(ime.disable());
    assert_eq!(ime.state(), ImeState::Disabled);
    assert!(!ime.should_route_key_down_to_ime(false, false, false));
    assert!(!ime.should_route_key_down_to_ime(false, true, false));

    // After refocus re-enables IME without resending SetPurpose, repeats still bypass IME.
    assert!(ime.should_route_key_down_to_ime(true, false, false));
    assert!(!ime.should_route_key_down_to_ime(true, true, false));

    assert!(ime.set_marked_text(false));
    assert!(ime.on_input_source_changed(false));
    assert!(!ime.should_route_key_down_to_ime(true, true, false));
}

#[test]
fn normal_and_password_purposes_keep_routing_repeats_to_ime() {
    let mut ime = MacosIme::default();
    assert!(ime.should_route_key_down_to_ime(true, true, false));
    assert!(!ime.should_route_key_down_to_ime(false, true, false));

    ime.set_purpose(ImePurpose::Terminal);
    assert!(!ime.should_route_key_down_to_ime(true, true, false));

    ime.set_purpose(ImePurpose::Password);
    assert!(ime.should_route_key_down_to_ime(true, true, false));

    ime.set_purpose(ImePurpose::Normal);
    assert!(ime.should_route_key_down_to_ime(true, true, false));
}
