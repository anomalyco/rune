use winit::keyboard::{Key as WKey, KeyCode, ModifiersState, NamedKey, NativeKey};

use super::{Effect, Event, State, classify, step};
use crate::input::host_events::{ImeSync, KeyInput, ime_core, ime_sync_step, keyboard_core};
use crate::window::{map_key, map_mods};
use crate::{Cx, El, Env, Ime, Key, KeyEvent, Runtime, TextEdit, TextStyle, Tx, col, text_input};

fn swallow_parts(state: &mut State, logical: &WKey, text: Option<&str>, pressed: bool, repeat: bool) -> bool {
    let has_printable = text.is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control));
    let ev = classify(logical, has_printable, pressed, repeat);
    step(state, ev).into_iter().any(|e| e == Effect::SwallowEscape)
}

#[test]
fn dead_key_then_escape_swallows_press_repeats_and_release_only() {
    let mut s = State::default();
    assert_eq!(s, State::Idle);

    // Dead key press (us(intl) dead_acute or cn(altgr-pinyin) dead_caron) enters Pending.
    assert!(!swallow_parts(&mut s, &WKey::Dead(Some('\'')), None, true, false));
    assert_eq!(s, State::Pending);

    // Dead key auto-repeat and release keep Pending intact.
    assert!(!swallow_parts(&mut s, &WKey::Unidentified(NativeKey::Unidentified), None, true, true));
    assert_eq!(s, State::Pending);
    assert!(!swallow_parts(&mut s, &WKey::Unidentified(NativeKey::Unidentified), None, false, false));
    assert_eq!(s, State::Pending);

    // Escape press cancels the pending dead key and is swallowed.
    assert!(swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), None, true, false));
    assert_eq!(s, State::SwallowingEscape);

    // Holding Escape (auto-repeat) and releasing it are also swallowed.
    assert!(swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), None, true, true));
    assert_eq!(s, State::SwallowingEscape);
    assert!(swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), Some("\x1b"), false, false));
    assert_eq!(s, State::Idle);

    // The next ordinary Escape press is delivered normally.
    assert!(!swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), Some("\x1b"), true, false));
    assert_eq!(s, State::Idle);
    assert!(!swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), Some("\x1b"), false, false));
    assert_eq!(s, State::Idle);
}

#[test]
fn dead_key_survives_modifiers_and_is_cleared_by_follow_up_keys_or_reset() {
    let mut s = State::default();

    // Dead key -> Shift / Alt / Control / AltGraph / Super / CapsLock -> Escape still cancels dead key.
    for modifier in [
        NamedKey::Shift,
        NamedKey::Alt,
        NamedKey::Control,
        NamedKey::AltGraph,
        NamedKey::Super,
        NamedKey::CapsLock,
    ] {
        assert!(!swallow_parts(&mut s, &WKey::Dead(None), None, true, false));
        assert!(!swallow_parts(&mut s, &WKey::Named(modifier), None, true, false));
        assert_eq!(s, State::Pending, "modifier press {modifier:?} must keep Pending");
        assert!(!swallow_parts(&mut s, &WKey::Named(modifier), None, false, false));
        assert_eq!(s, State::Pending, "modifier release {modifier:?} must keep Pending");
        assert!(swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), None, true, false));
        assert!(swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), None, false, false));
        assert_eq!(s, State::Idle);
    }

    // Completing with a composed character ('á') clears Pending; next Escape is delivered.
    assert!(!swallow_parts(&mut s, &WKey::Dead(Some('\'')), None, true, false));
    assert!(!swallow_parts(&mut s, &WKey::Character("á".into()), Some("á"), true, false));
    assert_eq!(s, State::Idle);
    assert!(!swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), Some("\x1b"), true, false));

    // A second dead key carrying printable text (e.g. "''") completes the sequence and clears Pending.
    assert!(!swallow_parts(&mut s, &WKey::Dead(Some('\'')), None, true, false));
    assert!(!swallow_parts(&mut s, &WKey::Dead(Some('\'')), Some("''"), true, false));
    assert_eq!(s, State::Idle);
    assert!(!swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), Some("\x1b"), true, false));

    // An invalid follow-up key ('q' or Backspace) cancels compose and clears Pending.
    for follow_up in [WKey::Character("q".into()), WKey::Named(NamedKey::Backspace)] {
        assert!(!swallow_parts(&mut s, &WKey::Dead(Some('\'')), None, true, false));
        assert!(!swallow_parts(&mut s, &follow_up, None, true, false));
        assert_eq!(s, State::Idle);
        assert!(!swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), Some("\x1b"), true, false));
    }

    // Multi_key (Compose) followed by prefix key then Escape is also swallowed.
    assert!(!swallow_parts(&mut s, &WKey::Named(NamedKey::Compose), None, true, false));
    assert_eq!(s, State::Pending);
    assert!(!swallow_parts(&mut s, &WKey::Dead(None), None, true, false));
    assert_eq!(s, State::Pending);
    assert!(swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), None, true, false));
    assert!(swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), None, false, false));
    assert_eq!(s, State::Idle);

    // Lost Escape release never traps a subsequent fresh Escape press.
    assert!(!swallow_parts(&mut s, &WKey::Dead(Some('\'')), None, true, false));
    assert!(swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), None, true, false));
    assert_eq!(s, State::SwallowingEscape);
    assert!(!swallow_parts(&mut s, &WKey::Named(NamedKey::Escape), Some("\x1b"), true, false));
    assert_eq!(s, State::Idle);

    // Explicit Reset clears Pending and SwallowingEscape.
    assert!(!swallow_parts(&mut s, &WKey::Dead(Some('\'')), None, true, false));
    assert_eq!(step(&mut s, Event::Reset).into_iter().count(), 0);
    assert_eq!(s, State::Idle);
}

#[test]
fn arm_swallow_escape_handles_layer_shell_repeats_release_and_reset() {
    let mut s = State::default();
    s.arm_swallow_escape();
    assert_eq!(s, State::SwallowingEscape);
    // Repeat and release of the cancelling Escape are swallowed.
    assert!(s.step_escape_swallow(true, true, true));
    assert_eq!(s, State::SwallowingEscape);
    // Unrelated key while Escape is still held passes through.
    assert!(!s.step_escape_swallow(false, true, false));
    assert_eq!(s, State::SwallowingEscape);
    // Matching Escape release is swallowed and returns to Idle.
    assert!(s.step_escape_swallow(true, false, false));
    assert_eq!(s, State::Idle);
    // Next Escape press delivers normally.
    assert!(!s.step_escape_swallow(true, true, false));
    // Reset clears armed state cleanly.
    s.arm_swallow_escape();
    s.reset();
    assert_eq!(s, State::Idle);
    assert!(!s.step_escape_swallow(true, false, false));
}

#[derive(Default)]
struct EditorState {
    edit: TextEdit,
    other: TextEdit,
    rename_focused: bool,
    other_focused: bool,
    input_escapes: u32,
    other_escapes: u32,
    app_escapes: u32,
    escape_ups: u32,
    consume_input_escape: bool,
}

fn editor_view(s: &EditorState, _: &mut Cx<EditorState>) -> El {
    col()
        .size(320.0, 140.0)
        .on_key_up(|s: &mut EditorState, ev: &KeyEvent, _: &mut Tx| {
            if ev.key == Key::Escape {
                s.escape_ups += 1;
                return true;
            }
            false
        })
        .child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("rename")
                .label("Rename")
                .size(280.0, 36.0)
                .on_focus_change(|s: &mut EditorState, f, _: &mut Tx| s.rename_focused = f)
                .on_edit(|s: &mut EditorState| &mut s.edit)
                .on_input_key(|s: &mut EditorState, ev: &KeyEvent, _: &mut Tx| {
                    if ev.key == Key::Escape {
                        s.input_escapes += 1;
                        return s.consume_input_escape;
                    }
                    false
                }),
        )
        .child(
            text_input(&s.other, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("other")
                .label("Other")
                .size(280.0, 36.0)
                .on_focus_change(|s: &mut EditorState, f, _: &mut Tx| s.other_focused = f)
                .on_edit(|s: &mut EditorState| &mut s.other)
                .on_input_key(|s: &mut EditorState, ev: &KeyEvent, _: &mut Tx| {
                    if ev.key == Key::Escape {
                        s.other_escapes += 1;
                        return true;
                    }
                    false
                }),
        )
}

#[allow(clippy::too_many_arguments)]
fn deliver_key(
    rt: &mut Runtime<EditorState>,
    ime: &mut ImeSync,
    physical: KeyCode,
    logical_winit: WKey,
    text: Option<&str>,
    mods: ModifiersState,
    pressed: bool,
    repeat: bool,
) {
    let suppress = ime.step_dead_key_parts(&logical_winit, text, pressed, repeat);
    let logical = (!suppress && (pressed || rt.core().wants_key_up()))
        .then(|| map_key(&logical_winit, mods))
        .flatten();
    let input_text = (!suppress && pressed).then(|| text.map(str::to_owned)).flatten();
    let (core, mut app) = rt.split_mut();
    keyboard_core(
        core,
        &mut app,
        KeyInput {
            physical: Some(physical),
            logical,
            base: None,
            mods: map_mods(mods),
            pressed,
            repeat,
            unhandled: None,
            text: input_text,
            consumed_mods: Default::default(),
        },
    );
    rt.frame(0.0);
}

#[test]
fn runtime_swallows_dead_key_escape_and_delivers_ordinary_escape_and_composed_text() {
    let plain = ModifiersState::empty();
    let mut rt = Runtime::new(
        EditorState { consume_input_escape: true, ..Default::default() },
        editor_view,
        (320.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, _| {
        if ev.key == Key::Escape {
            s.app_escapes += 1;
            return true;
        }
        false
    });
    rt.frame(0.0);
    let mut ime = ImeSync::default();

    // Focus the rename field and sync host IME state.
    let (rx, ry) = rt.find("rename").unwrap();
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(0.0);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert!(rt.state.rename_focused);

    // 1. Dead key press + release -> Escape press + release:
    //    Escape is swallowed; on_input_key, on_key, on_key_up, and TextEdit never see Key::Escape.
    deliver_key(&mut rt, &mut ime, KeyCode::Quote, WKey::Dead(Some('\'')), None, plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Quote, WKey::Unidentified(NativeKey::Unidentified), None, plain, false, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), None, plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, false, false);
    assert_eq!(rt.state.input_escapes, 0);
    assert_eq!(rt.state.app_escapes, 0);
    assert_eq!(rt.state.escape_ups, 0);
    assert!(rt.state.rename_focused);

    // 2. Dead key -> 'a' produces 'á', and the next Escape IS delivered normally.
    deliver_key(&mut rt, &mut ime, KeyCode::Quote, WKey::Dead(Some('\'')), None, plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::KeyA, WKey::Character("á".into()), Some("á"), plain, true, false);
    assert_eq!(rt.state.edit.text, "á");
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, false, false);
    assert_eq!(rt.state.input_escapes, 1);
    assert_eq!(rt.state.escape_ups, 1);

    // 3. Dead key -> Shift/Alt/Ctrl modifier -> Escape still cancels dead key cleanly.
    deliver_key(&mut rt, &mut ime, KeyCode::Quote, WKey::Dead(Some('\'')), None, plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::ShiftLeft, WKey::Named(NamedKey::Shift), None, ModifiersState::SHIFT, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::ShiftLeft, WKey::Named(NamedKey::Shift), None, plain, false, false);
    deliver_key(&mut rt, &mut ime, KeyCode::AltLeft, WKey::Named(NamedKey::Alt), None, ModifiersState::ALT, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::AltLeft, WKey::Named(NamedKey::Alt), None, plain, false, false);
    deliver_key(&mut rt, &mut ime, KeyCode::ControlLeft, WKey::Named(NamedKey::Control), None, ModifiersState::CONTROL, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::ControlLeft, WKey::Named(NamedKey::Control), None, plain, false, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), None, plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, false, false);
    assert_eq!(rt.state.input_escapes, 1);
    assert_eq!(rt.state.app_escapes, 0);
    assert_eq!(rt.state.escape_ups, 1);

    // 4. Ordinary Escape with no dead key IS delivered normally: reaches on_input_key and
    //    blurs the text field when declined, then reaches App::on_key once unfocused.
    rt.state.consume_input_escape = false;
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, false, false);
    assert_eq!(rt.state.input_escapes, 2);
    assert!(!rt.state.rename_focused, "ordinary Escape blurs the text field when on_input_key declines");
    assert_eq!(rt.state.escape_ups, 2);
    // Unfocused: dead key -> Escape does not reach App::on_key; ordinary Escape does.
    deliver_key(&mut rt, &mut ime, KeyCode::Quote, WKey::Dead(Some('\'')), None, plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), None, plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, false, false);
    assert_eq!(rt.state.app_escapes, 0);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, false, false);
    assert_eq!(rt.state.app_escapes, 1);

    // 5. Focus move between fields sets ime_reset and clears pending dead key via ime_sync_step.
    rt.state.consume_input_escape = true;
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(0.0);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);
    deliver_key(&mut rt, &mut ime, KeyCode::Quote, WKey::Dead(Some('\'')), None, plain, true, false);
    let (ox, oy) = rt.find("other").unwrap();
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    rt.frame(0.0);
    assert!(rt.state.other_focused);
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert!(step.cancel, "focus move between fields triggers IME/dead-key cancel");
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, false, false);
    assert_eq!(rt.state.other_escapes, 1, "Escape after field switch must not be swallowed");

    // 6. Window blur (ime.clear()) clears pending dead key so Escape after refocus is delivered.
    deliver_key(&mut rt, &mut ime, KeyCode::Quote, WKey::Dead(Some('\'')), None, plain, true, false);
    ime.clear();
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, true, false);
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, false, false);
    assert_eq!(rt.state.other_escapes, 2, "Escape after blur/clear must not be swallowed");

    // 7. When IME preedit is active and clears, subsequent Escape works with no regression.
    ime_core(rt.core_mut(), None, Ime::Preedit("a".into(), Some((0, 1)), Vec::new()));
    rt.frame(0.0);
    ime.reset_dead_key();
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, true, false);
    assert_eq!(rt.state.other_escapes, 2, "Escape during Ime::Preedit is consumed by IME");
    ime_core(rt.core_mut(), None, Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(0.0);
    ime.reset_dead_key();
    deliver_key(&mut rt, &mut ime, KeyCode::Escape, WKey::Named(NamedKey::Escape), Some("\x1b"), plain, true, false);
    assert_eq!(rt.state.other_escapes, 3, "Escape after Ime::Preedit clears is delivered normally");
}
