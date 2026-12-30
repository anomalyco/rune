//! Host-side tests verifying that Android IME and hardware-key edits preserve the visible caret
//! when a word is marked with `setComposingRegion` (#13673).

use crate::edit::{IME_WINDOW_BYTES, Ime};
use crate::{Key, KeyEvent};

use super::ime_window::{ImeEdit, SelectionState, finish_before_text_input};
use super::ime_window_tests::TestHost;
use super::input::{
    IME_ACTION_DONE, IME_ACTION_UNSPECIFIED, KEYCODE_A, KEYCODE_DEL, KEYCODE_ENTER,
    KEYCODE_FORWARD_DEL, KEYCODE_INSERT, KEYCODE_SPACE, KEYCODE_TAB, META_CTRL_MASK,
    META_SHIFT_MASK, TextInputAction, apply_text_input_with_driver, map_editor_action, map_key,
};
use super::machine::Effect;

fn compose_region_at(h: &mut TestHost, caret_u16: i32, start_u16: i32, end_u16: i32) {
    assert!(h.ime_edit(ImeEdit::SetSelection { start: caret_u16, end: caret_u16 }));
    let _ = h.step_frame();
    assert!(h.ime_edit(ImeEdit::SetComposingRegion { start: start_u16, end: end_u16 }));
    let _ = h.step_frame();
    assert!(h.ime_window.is_composing());
}

fn dispatch_action(h: &mut TestHost, action: TextInputAction) -> bool {
    let ime_window = &mut h.ime_window;
    h.rt.with_scoped_driver(|core, app| {
        let mut accepted = finish_before_text_input(core, ime_window, &action);
        accepted |= apply_text_input_with_driver(core, app, action);
        accepted
    })
}

fn send_hw_key(h: &mut TestHost, code: i32, meta: i32, unicode: char, base: char) {
    let mapped = map_key(code, meta, unicode as i32, base as i32).expect("mapped key");
    assert!(dispatch_action(h, TextInputAction::mapped_key_down(mapped, false)));
}

fn run_batch(h: &mut TestHost, edits: &[ImeEdit]) -> (String, (usize, usize)) {
    for edit in edits {
        assert!(h.ime_edit(edit.clone()), "edit rejected: {edit:?}");
    }
    let shadow_before = (h.ime_window.window_text(), h.ime_window.selection_state());
    let (_, sync) = h.step_frame();
    assert!(!sync.restart_input, "unexpected restartInput for {edits:?}");
    let shadow_after = (h.ime_window.window_text(), h.ime_window.selection_state());
    assert_eq!(shadow_after, shadow_before, "shadow drifted after {edits:?}");
    (h.rt.state.edit.display().0.to_string(), h.rt.state.edit.range())
}

#[test]
fn finish_composing_text_preserves_caret_at_start_middle_and_end() {
    let commit = |s: &str| ImeEdit::CommitText(s.into());
    let preedit = |s: &str| ImeEdit::SetComposingText { text: s.into(), new_cursor_position: 1 };
    let del = |before, after| ImeEdit::DeleteSurrounding { before, after, in_code_points: false };

    let sample = "hello wonderful day";
    let cases = [
        (sample, 6, 6, 15, vec![commit("t")], "hello twonderful day"),
        (sample, 10, 6, 15, vec![commit("t")], "hello wondterful day"),
        (sample, 15, 6, 15, vec![commit("t")], "hello wonderfult day"),
        (sample, 10, 6, 15, vec![commit("a"), commit("b")], "hello wondaberful day"),
        (sample, 10, 6, 15, vec![commit("\n")], "hello wond\nerful day"),
        (sample, 10, 6, 15, vec![preedit("t"), preedit("te")], "hello wondteerful day"),
        (sample, 6, 6, 15, vec![del(1, 0)], "hellowonderful day"),
        (sample, 10, 6, 15, vec![del(1, 0)], "hello wonerful day"),
        (sample, 10, 6, 15, vec![del(1, 0), del(1, 0)], "hello woerful day"),
        (sample, 10, 6, 15, vec![del(0, 1)], "hello wondrful day"),
        (sample, 15, 6, 15, vec![del(1, 0)], "hello wonderfu day"),
        ("one\nwonderful\ntwo", 8, 4, 13, vec![commit("t")], "one\nwondterful\ntwo"),
        // UTF-16: "😀 "(3) + "café😀x"(7, with 'é' 2B/1u16 and '😀' 4B/2u16).
        ("😀 café😀x", 6, 3, 10, vec![commit("t")], "😀 cafté😀x"),
        ("😀 café😀x", 9, 3, 10, vec![del(1, 0)], "😀 caféx"),
    ];

    for (initial, caret, start, end, follow_up, expected) in cases {
        for split_frame in [false, true] {
            let mut h = TestHost::new(initial);
            let _ = h.focus_at(20.0);
            compose_region_at(&mut h, caret, start, end);
            assert!(h.ime_edit(ImeEdit::FinishComposingText));
            if split_frame {
                let (_, sync) = h.step_frame();
                assert!(!sync.restart_input);
                let sel = h.ime_window.selection_state().expect("active window");
                assert_eq!(
                    (sel.sel_start, sel.sel_end, sel.composing_start, sel.composing_end),
                    (caret, caret, -1, -1),
                    "caret moved on finish for {initial:?} at {caret}",
                );
            }
            let (got, _) = run_batch(&mut h, &follow_up);
            assert_eq!(got, expected, "initial={initial:?} caret={caret} split={split_frame}");
        }
    }
}

#[test]
fn finish_composing_text_preserves_caret_with_nonzero_window_origin() {
    let prefix = "alpha beta\n".repeat(IME_WINDOW_BYTES / 8);
    let initial = format!("{prefix}wonderful end");
    let mut h = TestHost::new(&initial);
    let _ = h.focus_at(20.0);
    let word_byte = prefix.len();
    h.set_selection(word_byte + 4, word_byte + 4);
    let origin = h.ime_window.origin().expect("active window");
    assert!(origin > 0, "expected scrolled IME window origin");

    let caret_u16 = h.ime_window.selection_state().expect("selection").sel_start;
    let start_u16 = caret_u16 - 4;
    let end_u16 = start_u16 + 9;
    assert!(h.ime_edit(ImeEdit::SetComposingRegion { start: start_u16, end: end_u16 }));
    let _ = h.step_frame();

    let (got, range) = run_batch(&mut h, &[ImeEdit::FinishComposingText, ImeEdit::CommitText("t".into())]);
    assert_eq!(got, format!("{prefix}wondterful end"));
    assert_eq!(range, (word_byte + 5, word_byte + 5));
}

#[test]
fn empty_set_composing_region_preserves_caret_and_nonempty_skips_extra_select() {
    for (start, end) in [(0, 0), (10, 10), (15, 15)] {
        let mut h = TestHost::new("hello wonderful day");
        let _ = h.focus_at(20.0);
        compose_region_at(&mut h, 10, 6, 15);
        let (got, range) = run_batch(
            &mut h,
            &[ImeEdit::SetComposingRegion { start, end }, ImeEdit::CommitText("t".into())],
        );
        assert_eq!((got.as_str(), range), ("hello wondterful day", (11, 11)));
    }

    // Replacing one non-empty composing region with another selects only the new region.
    let mut h = TestHost::new("hello wonderful day");
    let _ = h.focus_at(20.0);
    compose_region_at(&mut h, 10, 6, 15);
    let actions = h.ime_window.apply_edit(ImeEdit::SetComposingRegion { start: 6, end: 12 });
    assert_eq!(
        actions,
        vec![
            TextInputAction::FinishCompositionFromIme,
            TextInputAction::Ime(Ime::Select(6..12)),
            TextInputAction::Ime(Ime::Preedit("wonder".into(), Some((4, 4)), Vec::new())),
        ],
    );
}

#[test]
fn whole_word_replacement_and_replace_text_still_replace_composed_word() {
    let replace = || ImeEdit::CommitText("wonderfully".into());
    let sequences = [
        vec![replace()],
        vec![ImeEdit::FinishComposingText, ImeEdit::SetSelection { start: 6, end: 15 }, replace()],
        vec![
            ImeEdit::FinishComposingText,
            ImeEdit::SetComposingRegion { start: 6, end: 15 },
            replace(),
        ],
    ];
    for seq in sequences {
        for caret in [6, 10, 15] {
            let mut h = TestHost::new("hello wonderful day");
            let _ = h.focus_at(20.0);
            compose_region_at(&mut h, caret, 6, 15);
            let (got, range) = run_batch(&mut h, &seq);
            assert_eq!((got.as_str(), range), ("hello wonderfully day", (17, 17)));
        }
    }
}

#[test]
fn hardware_keys_commit_composing_region_at_visible_cursor() {
    let key_x = KEYCODE_A + ('x' as i32 - 'a' as i32);
    let key_c = KEYCODE_A + ('c' as i32 - 'a' as i32);
    let key_e = KEYCODE_A + ('e' as i32 - 'a' as i32);
    let cases = [
        ("letter start", 6, key_x, 0, 'x', 'x', "hello xwonderful day", 7),
        ("letter mid", 10, key_x, 0, 'x', 'x', "hello wondxerful day", 11),
        ("letter end", 15, key_x, 0, 'x', 'x', "hello wonderfulx day", 16),
        ("shifted letter", 10, key_x, META_SHIFT_MASK, 'X', 'x', "hello wondXerful day", 11),
        ("accented letter", 10, key_e, 0, 'é', 'e', "hello wondéerful day", 12),
        ("space", 10, KEYCODE_SPACE, 0, ' ', ' ', "hello wond erful day", 11),
        ("backspace start", 6, KEYCODE_DEL, 0, '\0', '\0', "hellowonderful day", 5),
        ("backspace mid", 10, KEYCODE_DEL, 0, '\0', '\0', "hello wonerful day", 9),
        ("backspace end", 15, KEYCODE_DEL, 0, '\0', '\0', "hello wonderfu day", 14),
        ("delete mid", 10, KEYCODE_FORWARD_DEL, 0, '\0', '\0', "hello wondrful day", 10),
        ("delete end", 15, KEYCODE_FORWARD_DEL, 0, '\0', '\0', "hello wonderfulday", 15),
    ];

    for (label, caret, code, meta, unicode, base, expected, expected_caret) in cases {
        let mut h = TestHost::new("hello wonderful day");
        let _ = h.focus_at(20.0);
        compose_region_at(&mut h, caret, 6, 15);
        send_hw_key(&mut h, code, meta, unicode, base);
        let (effects, sync) = h.step_frame();
        assert!(!sync.restart_input, "{label} must not restart IME");
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::SetIme { restart: true, .. })),
            "{label} unexpectedly emitted restarting SetIme",
        );
        assert_eq!(h.rt.state.edit.text, expected, "{label}");
        assert_eq!(h.rt.state.edit.range(), (expected_caret, expected_caret), "{label}");
        assert!(h.rt.state.edit.preedit().is_none(), "{label}");
    }

    // Hardware Enter breaks at the visible caret and keeps restarting the IME.
    let mut h = TestHost::new("hello wonderful day");
    let _ = h.focus_at(20.0);
    compose_region_at(&mut h, 10, 6, 15);
    send_hw_key(&mut h, KEYCODE_ENTER, 0, '\n', '\n');
    let (effects, _) = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "hello wond\nerful day");
    assert_eq!(h.rt.state.edit.range(), (11, 11));
    assert!(h.rt.state.edit.preedit().is_none());
    assert!(effects.iter().any(|e| matches!(e, Effect::SetIme { editor: Some(_), restart: true })));

    // Ctrl+C and Ctrl+X see a collapsed caret, not the whole composed word.
    for (code, ch) in [(key_c, 'c'), (key_x, 'x')] {
        let mut h = TestHost::new("hello wonderful day");
        let _ = h.focus_at(20.0);
        compose_region_at(&mut h, 10, 6, 15);
        send_hw_key(&mut h, code, META_CTRL_MASK, '\0', ch);
        let _ = h.step_frame();
        assert_eq!(h.rt.state.edit.text, "hello wonderful day");
        assert_eq!(h.rt.state.edit.range(), (10, 10));
        assert!(h.rt.state.edit.preedit().is_none());
    }

    // Tab and Insert also commit at the visible caret before running.
    for code in [KEYCODE_TAB, KEYCODE_INSERT] {
        let mut h = TestHost::new("hello wonderful day");
        let _ = h.focus_at(20.0);
        compose_region_at(&mut h, 10, 6, 15);
        send_hw_key(&mut h, code, 0, '\0', '\0');
        let _ = h.step_frame();
        assert_eq!(h.rt.state.edit.text, "hello wonderful day");
        assert_eq!(h.rt.state.edit.range(), (10, 10));
        assert!(h.rt.state.edit.preedit().is_none());
    }

    // Unrelated keys leave the open composition untouched.
    let mut h = TestHost::new("hello wonderful day");
    let _ = h.focus_at(20.0);
    compose_region_at(&mut h, 10, 6, 15);
    for key in [Key::Function(5), Key::PageDown, Key::Escape] {
        let action = TextInputAction::key_down(KeyEvent::from(key), false);
        assert!(!finish_before_text_input(h.rt.core_mut(), &mut h.ime_window, &action));
        assert!(h.ime_window.is_composing());
    }
}

#[test]
fn hardware_keys_replace_explicit_selection_and_handle_bursts_and_recomposition() {
    let key_x = KEYCODE_A + ('x' as i32 - 'a' as i32);
    let mut h = TestHost::new("hello wonderful day");
    let _ = h.focus_at(20.0);
    h.set_selection(6, 15);
    send_hw_key(&mut h, key_x, 0, 'x', 'x');
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "hello x day");

    // Multiple hardware keys arriving before the next frame stay ordered at the caret.
    let mut h = TestHost::new("hello wonderful day");
    let _ = h.focus_at(20.0);
    compose_region_at(&mut h, 10, 6, 15);
    for (i, ch) in ['a', 'b', 'c'].into_iter().enumerate() {
        send_hw_key(&mut h, KEYCODE_A + i as i32, 0, ch, ch);
    }
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "hello wondabcerful day");
    assert_eq!(h.rt.state.edit.range(), (13, 13));

    // Recomposition after each typed key updates selection without restarting the IME.
    let mut h = TestHost::new("hello wonderful day");
    let _ = h.focus_at(20.0);
    compose_region_at(&mut h, 15, 6, 15);
    for (i, ch) in ['a', 'b'].into_iter().enumerate() {
        send_hw_key(&mut h, KEYCODE_A + i as i32, 0, ch, ch);
        let (_, sync) = h.step_frame();
        let end = 16 + i as i32;
        assert!(!sync.restart_input);
        assert_eq!(
            sync.update_selection,
            Some(SelectionState { sel_start: end, sel_end: end, composing_start: -1, composing_end: -1 }),
        );
        assert!(h.ime_edit(ImeEdit::SetComposingRegion { start: 6, end }));
        let _ = h.step_frame();
    }
    assert!(h.ime_edit(ImeEdit::FinishComposingText));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "hello wonderfulab day");
}

#[test]
fn editor_action_commits_composing_region_at_visible_cursor_and_restarts_ime() {
    for action_code in [IME_ACTION_UNSPECIFIED, IME_ACTION_DONE] {
        for (caret, expected, expected_caret) in [
            (6, "hello \nwonderful day", 7),
            (10, "hello wond\nerful day", 11),
            (15, "hello wonderful\n day", 16),
        ] {
            let mut h = TestHost::new("hello wonderful day");
            let _ = h.focus_at(20.0);
            compose_region_at(&mut h, caret, 6, 15);
            let event = map_editor_action(action_code).expect("mapped editor action");
            assert!(dispatch_action(&mut h, TextInputAction::EditorAction(event)));
            let (effects, _) = h.step_frame();
            assert_eq!(h.rt.state.edit.text, expected, "action={action_code} caret={caret}");
            assert_eq!(h.rt.state.edit.range(), (expected_caret, expected_caret));
            assert!(h.rt.state.edit.preedit().is_none());
            assert!(
                effects.iter().any(|e| matches!(e, Effect::SetIme { editor: Some(_), restart: true })),
                "editor action {action_code} should keep restarting IME",
            );
        }
    }
}
