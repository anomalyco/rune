use crate::machine::{Attempt, Seq};
use crate::{Cx, El, Env, Key, KeyEvent, KeyModifierState, Mods, OptionAsAlt, PhysicalKeyCode, Runtime, TextEdit, TextStyle, col, text_input};

use super::keys::*;
use super::machine::{self, Effect, Event, LinkState, State};

fn raw(hid_usage: isize, modifier_flags: isize, chars: &str, unmod: &str) -> RawUiKey {
    RawUiKey {
        hid_usage,
        modifier_flags,
        characters: chars.to_owned(),
        characters_ignoring_modifiers: unmod.to_owned(),
    }
}

fn collect(state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(state, event).into_iter().collect()
}

fn attached_state() -> State {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (820.0, 1180.0),
            scale: 2.0,
            dark: true,
            safe_area: [24.0, 0.0, 20.0, 0.0],
        },
    );
    let _ = collect(&mut s, Event::frame_done(false, None));
    assert_eq!(s.link, LinkState::Stopped);
    s
}

#[test]
fn map_mods_routes_command_to_cmd_and_logo_like_macos() {
    assert_eq!(map_mods(0), Mods::default());

    let cmd = map_mods(UI_KEY_MODIFIER_COMMAND);
    assert_eq!(
        cmd,
        Mods {
            cmd: true,
            logo: true,
            ctrl: false,
            alt: false,
            shift: false,
        }
    );
    assert!(cmd.primary());

    let ctrl = map_mods(UI_KEY_MODIFIER_CONTROL);
    assert_eq!(
        ctrl,
        Mods {
            ctrl: true,
            cmd: false,
            logo: false,
            alt: false,
            shift: false,
        }
    );

    let all = map_mods(
        UI_KEY_MODIFIER_SHIFT
            | UI_KEY_MODIFIER_CONTROL
            | UI_KEY_MODIFIER_ALTERNATE
            | UI_KEY_MODIFIER_COMMAND
            | UI_KEY_MODIFIER_ALPHA_SHIFT
            | UI_KEY_MODIFIER_NUMERIC_PAD,
    );
    assert_eq!(
        all,
        Mods {
            shift: true,
            cmd: true,
            alt: true,
            ctrl: true,
            logo: true,
        }
    );

    assert!(!map_key_modifier_state(0).caps_lock());
    assert!(map_key_modifier_state(UI_KEY_MODIFIER_ALPHA_SHIFT).caps_lock());
}

#[test]
fn maps_arrows_navigation_editing_and_system_keys() {
    let cases = [
        (HID_KEYBOARD_LEFT_ARROW, PhysicalKeyCode::ArrowLeft, Key::Left, true),
        (HID_KEYBOARD_RIGHT_ARROW, PhysicalKeyCode::ArrowRight, Key::Right, true),
        (HID_KEYBOARD_UP_ARROW, PhysicalKeyCode::ArrowUp, Key::Up, true),
        (HID_KEYBOARD_DOWN_ARROW, PhysicalKeyCode::ArrowDown, Key::Down, true),
        (HID_KEYBOARD_ESCAPE, PhysicalKeyCode::Escape, Key::Escape, true),
        (HID_KEYBOARD_TAB, PhysicalKeyCode::Tab, Key::Tab, true),
        (HID_KEYBOARD_RETURN_OR_ENTER, PhysicalKeyCode::Enter, Key::Enter, true),
        (HID_KEYPAD_ENTER, PhysicalKeyCode::NumpadEnter, Key::Enter, true),
        (HID_KEYBOARD_DELETE_OR_BACKSPACE, PhysicalKeyCode::Backspace, Key::Backspace, true),
        (HID_KEYBOARD_DELETE_FORWARD, PhysicalKeyCode::Delete, Key::Delete, true),
        (HID_KEYBOARD_HOME, PhysicalKeyCode::Home, Key::Home, true),
        (HID_KEYBOARD_END, PhysicalKeyCode::End, Key::End, true),
        (HID_KEYBOARD_PAGE_UP, PhysicalKeyCode::PageUp, Key::PageUp, true),
        (HID_KEYBOARD_PAGE_DOWN, PhysicalKeyCode::PageDown, Key::PageDown, true),
        (HID_KEYBOARD_INSERT, PhysicalKeyCode::Insert, Key::Insert, true),
        (HID_KEYBOARD_CAPS_LOCK, PhysicalKeyCode::CapsLock, Key::CapsLock, false),
        (HID_KEYPAD_NUM_LOCK, PhysicalKeyCode::NumLock, Key::NumLock, false),
        (HID_KEYBOARD_SCROLL_LOCK, PhysicalKeyCode::ScrollLock, Key::ScrollLock, false),
        (HID_KEYBOARD_PRINT_SCREEN, PhysicalKeyCode::PrintScreen, Key::PrintScreen, false),
        (HID_KEYBOARD_PAUSE, PhysicalKeyCode::Pause, Key::Pause, false),
        (HID_KEYBOARD_APPLICATION, PhysicalKeyCode::ContextMenu, Key::ContextMenu, false),
    ];

    for (hid, expected_phys, expected_key, expected_repeats) in cases {
        let m = map_ui_key(&raw(hid, 0, "", ""), true).expect("key must map");
        assert_eq!(m.physical, Some(expected_phys), "hid={hid:#x}");
        assert_eq!(m.logical, Some(KeyEvent::from(expected_key)), "hid={hid:#x}");
        assert_eq!(m.repeats, expected_repeats, "hid={hid:#x}");
        assert!(!m.is_modifier);
    }

    // Enter and Tab carry standard control text on press, none on release, and zero consumed_mods.
    let enter_down = map_ui_key(&raw(HID_KEYBOARD_RETURN_OR_ENTER, 0, "\r", "\r"), true).unwrap();
    assert_eq!(enter_down.text.as_deref(), Some("\r"));
    assert_eq!(enter_down.consumed_mods, Mods::default());

    let enter_up = map_ui_key(&raw(HID_KEYBOARD_RETURN_OR_ENTER, 0, "\r", "\r"), false).unwrap();
    assert_eq!(enter_up.text, None);

    let shift_tab = map_ui_key(&raw(HID_KEYBOARD_TAB, UI_KEY_MODIFIER_SHIFT, "\t", "\t"), true).unwrap();
    assert_eq!(shift_tab.logical.as_ref().map(|e| &e.key), Some(&Key::Tab));
    assert!(shift_tab.logical.as_ref().unwrap().mods.shift);
    assert_eq!(shift_tab.text.as_deref(), Some("\t"));
    assert_eq!(shift_tab.consumed_mods, Mods::default());
}

#[test]
fn maps_all_function_keys_f1_through_f24() {
    for n in 1u8..=12 {
        let hid = HID_KEYBOARD_F1 + isize::from(n - 1);
        let m = map_ui_key(&raw(hid, 0, "", ""), true).unwrap();
        assert_eq!(m.logical, Some(KeyEvent::from(Key::Function(n))));
        assert!(m.physical.is_some());
        assert!(m.repeats);
    }
    for n in 13u8..=24 {
        let hid = HID_KEYBOARD_F13 + isize::from(n - 13);
        let m = map_ui_key(&raw(hid, 0, "", ""), true).unwrap();
        assert_eq!(m.logical, Some(KeyEvent::from(Key::Function(n))));
        assert!(m.physical.is_some());
        assert!(m.repeats);
    }
    assert_eq!(physical_key_from_hid(HID_KEYBOARD_F1), Some(PhysicalKeyCode::F1));
    assert_eq!(physical_key_from_hid(HID_KEYBOARD_F12), Some(PhysicalKeyCode::F12));
    assert_eq!(physical_key_from_hid(HID_KEYBOARD_F13), Some(PhysicalKeyCode::F13));
    assert_eq!(physical_key_from_hid(HID_KEYBOARD_F24), Some(PhysicalKeyCode::F24));
}

#[test]
fn maps_letters_digits_punctuation_space_and_numpad() {
    for i in 0..26u8 {
        let ch = (b'a' + i) as char;
        let s = ch.to_string();
        let m = map_ui_key(&raw(HID_KEYBOARD_A + isize::from(i), 0, &s, &s), true).unwrap();
        assert_eq!(m.logical, Some(KeyEvent::from(Key::Text(s.clone()))));
        assert_eq!(m.base, Some(ch));
        assert_eq!(m.text.as_deref(), Some(s.as_str()));
        assert_eq!(m.consumed_mods, Mods::default());
        assert!(m.physical.is_some());
    }

    // Shift+A marks shift as consumed and preserves lowercase `base: Some('a')`.
    let shift_a = map_ui_key(&raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_SHIFT, "A", "a"), true).unwrap();
    assert_eq!(shift_a.physical, Some(PhysicalKeyCode::KeyA));
    assert_eq!(
        shift_a.logical,
        Some(KeyEvent {
            key: Key::Text("A".into()),
            mods: Mods { shift: true, ..Mods::default() },
        })
    );
    assert_eq!(shift_a.base, Some('a'));
    assert_eq!(shift_a.text.as_deref(), Some("A"));
    assert_eq!(shift_a.consumed_mods, Mods { shift: true, ..Mods::default() });

    // Digits 1..=9 and 0.
    for (idx, digit) in ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'].into_iter().enumerate() {
        let hid = HID_KEYBOARD_1 + idx as isize;
        let s = digit.to_string();
        let m = map_ui_key(&raw(hid, 0, &s, &s), true).unwrap();
        assert_eq!(m.logical, Some(KeyEvent::from(Key::Text(s))));
        assert_eq!(m.base, Some(digit));
        assert!(m.physical.is_some());
    }

    // Space, Option+Space (NBSP), and Cmd+Space (stays `Key::Text(" ")` with `mods.cmd`).
    let space = map_ui_key(&raw(HID_KEYBOARD_SPACEBAR, 0, " ", " "), true).unwrap();
    assert_eq!(space.physical, Some(PhysicalKeyCode::Space));
    assert_eq!(space.logical, Some(KeyEvent::from(Key::Text(" ".into()))));
    assert_eq!(space.base, Some(' '));

    let opt_space = map_ui_key(
        &raw(HID_KEYBOARD_SPACEBAR, UI_KEY_MODIFIER_ALTERNATE, "\u{00a0}", " "),
        true,
    )
    .unwrap();
    assert_eq!(opt_space.logical.as_ref().map(|e| &e.key), Some(&Key::Text("\u{00a0}".into())));
    assert_eq!(opt_space.consumed_mods, Mods { alt: true, ..Mods::default() });

    let cmd_space = map_ui_key(&raw(HID_KEYBOARD_SPACEBAR, UI_KEY_MODIFIER_COMMAND, " ", " "), true).unwrap();
    assert_eq!(
        cmd_space.logical,
        Some(KeyEvent {
            key: Key::Text(" ".into()),
            mods: map_mods(UI_KEY_MODIFIER_COMMAND),
        })
    );
    assert!(cmd_space.logical.as_ref().unwrap().is_command(' '));

    // Numpad key mapping.
    let kp5 = map_ui_key(&raw(HID_KEYPAD_1 + 4, UI_KEY_MODIFIER_NUMERIC_PAD, "5", "5"), true).unwrap();
    assert_eq!(kp5.physical, Some(PhysicalKeyCode::Numpad5));
    assert_eq!(kp5.logical, Some(KeyEvent::from(Key::Text("5".into()))));
}

#[test]
fn maps_command_shortcuts_ctrl_bindings_option_text_and_dead_keys() {
    // ⌘A -> Key::Command('a') with cmd + logo, no ctrl, no consumed_mods.
    let cmd_a = map_ui_key(&raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_COMMAND, "a", "a"), true).unwrap();
    assert_eq!(cmd_a.physical, Some(PhysicalKeyCode::KeyA));
    assert_eq!(
        cmd_a.logical,
        Some(KeyEvent {
            key: Key::Command('a'),
            mods: Mods { cmd: true, logo: true, ..Mods::default() },
        })
    );
    assert_eq!(cmd_a.base, Some('a'));
    assert_eq!(cmd_a.consumed_mods, Mods::default());

    // ⇧⌘Z -> Key::Command('z') with shift + cmd + logo.
    let shift_cmd_z = map_ui_key(
        &raw(HID_KEYBOARD_Z, UI_KEY_MODIFIER_COMMAND | UI_KEY_MODIFIER_SHIFT, "Z", "z"),
        true,
    )
    .unwrap();
    assert_eq!(
        shift_cmd_z.logical,
        Some(KeyEvent {
            key: Key::Command('z'),
            mods: Mods { shift: true, cmd: true, logo: true, ..Mods::default() },
        })
    );

    // Non-ASCII layout (Cyrillic 'ф' on KeyA) under ⌘ falls back to US Command('a') while
    // keeping native `base: Some('ф')`.
    let cmd_cyr = map_ui_key(&raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_COMMAND, "ф", "ф"), true).unwrap();
    assert_eq!(cmd_cyr.logical.as_ref().map(|e| &e.key), Some(&Key::Command('a')));
    assert_eq!(cmd_cyr.base, Some('ф'));

    // Ctrl+A carries ASCII control byte "\x01" in `characters`; recovers "a" for Emacs bindings.
    let ctrl_a = map_ui_key(&raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_CONTROL, "\x01", "a"), true).unwrap();
    assert_eq!(
        ctrl_a.logical,
        Some(KeyEvent {
            key: Key::Text("a".into()),
            mods: Mods { ctrl: true, ..Mods::default() },
        })
    );
    assert_eq!(ctrl_a.base, Some('a'));

    // Option+A on US Mac layout produces "å" with alt consumed.
    let opt_a = map_ui_key(&raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", "a"), true).unwrap();
    assert_eq!(opt_a.logical.as_ref().map(|e| &e.key), Some(&Key::Text("å".into())));
    assert_eq!(opt_a.base, Some('a'));
    assert_eq!(opt_a.consumed_mods, Mods { alt: true, ..Mods::default() });

    // Option+E dead key (empty `characters` with Option held) produces physical key only.
    let dead_e = map_ui_key(&raw(HID_KEYBOARD_A + 4, UI_KEY_MODIFIER_ALTERNATE, "", "e"), true).unwrap();
    assert_eq!(dead_e.physical, Some(PhysicalKeyCode::KeyE));
    assert_eq!(dead_e.logical, None);
    assert_eq!(dead_e.text, None);
    assert!(!dead_e.repeats);
}

#[test]
fn uikit_string_fallback_and_standalone_modifier_keys() {
    let fallback_left = map_ui_key(&raw(0, 0, "UIKeyInputLeftArrow", "UIKeyInputLeftArrow"), true).unwrap();
    assert_eq!(fallback_left.physical, None);
    assert_eq!(fallback_left.logical, Some(KeyEvent::from(Key::Left)));

    let fallback_esc = map_ui_key(&raw(0, 0, "UIKeyInputEscape", "UIKeyInputEscape"), true).unwrap();
    assert_eq!(fallback_esc.logical, Some(KeyEvent::from(Key::Escape)));

    let fallback_f5 = map_ui_key(&raw(0, 0, "UIKeyInputF5", "UIKeyInputF5"), true).unwrap();
    assert_eq!(fallback_f5.logical, Some(KeyEvent::from(Key::Function(5))));

    // Completely unknown key with empty characters returns None.
    assert_eq!(map_ui_key(&raw(0, 0, "", ""), true), None);

    // Standalone modifier keys map to physical codes only and never repeat.
    let mod_cases = [
        (HID_KEYBOARD_LEFT_CONTROL, UI_KEY_MODIFIER_CONTROL, PhysicalKeyCode::ControlLeft),
        (HID_KEYBOARD_LEFT_SHIFT, UI_KEY_MODIFIER_SHIFT, PhysicalKeyCode::ShiftLeft),
        (HID_KEYBOARD_LEFT_ALT, UI_KEY_MODIFIER_ALTERNATE, PhysicalKeyCode::AltLeft),
        (HID_KEYBOARD_LEFT_GUI, UI_KEY_MODIFIER_COMMAND, PhysicalKeyCode::SuperLeft),
        (HID_KEYBOARD_RIGHT_CONTROL, UI_KEY_MODIFIER_CONTROL, PhysicalKeyCode::ControlRight),
        (HID_KEYBOARD_RIGHT_SHIFT, UI_KEY_MODIFIER_SHIFT, PhysicalKeyCode::ShiftRight),
        (HID_KEYBOARD_RIGHT_ALT, UI_KEY_MODIFIER_ALTERNATE, PhysicalKeyCode::AltRight),
        (HID_KEYBOARD_RIGHT_GUI, UI_KEY_MODIFIER_COMMAND, PhysicalKeyCode::SuperRight),
    ];
    for (hid, flags, expected_phys) in mod_cases {
        assert!(is_modifier_hid(hid));
        let m = map_ui_key(&raw(hid, flags, "", ""), true).unwrap();
        assert_eq!(m.physical, Some(expected_phys));
        assert_eq!(m.logical, None);
        assert!(m.is_modifier);
        assert!(!m.repeats);
    }
}

#[test]
fn repeat_machine_handles_delay_interval_stale_attempts_replacement_and_cancellation() {
    let mut seq = Seq::default();
    let mut state = RepeatState::default();

    let left = map_ui_key(&raw(HID_KEYBOARD_LEFT_ARROW, 0, "", ""), true).unwrap();
    let right = map_ui_key(&raw(HID_KEYBOARD_RIGHT_ARROW, 0, "", ""), true).unwrap();
    let shift = map_ui_key(&raw(HID_KEYBOARD_LEFT_SHIFT, UI_KEY_MODIFIER_SHIFT, "", ""), true).unwrap();

    // Non-repeating modifier key never arms repeat.
    assert!(step_repeat(&mut seq, &mut state, RepeatEvent::Press(shift.clone())).is_empty());
    assert_eq!(state, RepeatState::Idle);

    // Pressing Left arms initial delay.
    let fx1: Vec<_> = step_repeat(&mut seq, &mut state, RepeatEvent::Press(left.clone()))
        .into_iter()
        .collect();
    let attempt1 = match fx1.as_slice() {
        [RepeatEffect::Schedule { attempt, secs }] => {
            assert_eq!(*secs, KEY_REPEAT_DELAY_SECS);
            *attempt
        }
        other => panic!("unexpected effects: {other:?}"),
    };

    // Wrong attempt is ignored.
    assert!(step_repeat(&mut seq, &mut state, RepeatEvent::Timer(Attempt(999))).is_empty());

    // Matching attempt emits repeat + arms repeat interval with a new attempt.
    let fx2: Vec<_> = step_repeat(&mut seq, &mut state, RepeatEvent::Timer(attempt1))
        .into_iter()
        .collect();
    let attempt2 = match fx2.as_slice() {
        [RepeatEffect::EmitRepeat(k), RepeatEffect::Schedule { attempt, secs }] => {
            assert_eq!(k, &left);
            assert_eq!(*secs, KEY_REPEAT_INTERVAL_SECS);
            *attempt
        }
        other => panic!("unexpected effects: {other:?}"),
    };
    assert_ne!(attempt1, attempt2);

    // Old attempt1 firing again is stale and ignored.
    assert!(step_repeat(&mut seq, &mut state, RepeatEvent::Timer(attempt1)).is_empty());

    // Releasing an unrelated key (Right) does NOT stop Left's repeat.
    assert!(step_repeat(&mut seq, &mut state, RepeatEvent::Release(right.clone())).is_empty());
    assert!(matches!(state, RepeatState::Holding { .. }));

    // Pressing Right replaces Left and invalidates attempt2.
    let fx3: Vec<_> = step_repeat(&mut seq, &mut state, RepeatEvent::Press(right.clone()))
        .into_iter()
        .collect();
    let attempt3 = match fx3.as_slice() {
        [RepeatEffect::Schedule { attempt, secs }] => {
            assert_eq!(*secs, KEY_REPEAT_DELAY_SECS);
            *attempt
        }
        other => panic!("unexpected effects: {other:?}"),
    };
    assert!(step_repeat(&mut seq, &mut state, RepeatEvent::Timer(attempt2)).is_empty());

    // Releasing a modifier key stops active repeat so chords never keep firing without their modifier.
    assert!(step_repeat(&mut seq, &mut state, RepeatEvent::Release(shift)).is_empty());
    assert_eq!(state, RepeatState::Idle);
    assert!(step_repeat(&mut seq, &mut state, RepeatEvent::Timer(attempt3)).is_empty());

    // Re-arm and stop via ModifiersChanged + Cancel.
    let _ = step_repeat(&mut seq, &mut state, RepeatEvent::Press(left.clone()));
    assert!(matches!(state, RepeatState::Holding { .. }));
    let _ = step_repeat(
        &mut seq,
        &mut state,
        RepeatEvent::ModifiersChanged(Mods { cmd: true, logo: true, ..Mods::default() }),
    );
    assert_eq!(state, RepeatState::Idle);

    let _ = step_repeat(&mut seq, &mut state, RepeatEvent::Press(left));
    assert!(matches!(state, RepeatState::Holding { .. }));
    let _ = step_repeat(&mut seq, &mut state, RepeatEvent::Cancel);
    assert_eq!(state, RepeatState::Idle);
}

#[test]
fn machine_integrates_hardware_keys_repeat_and_background_keys_lost() {
    let mut s = attached_state();

    // KeyDown wakes the idle display link, delivers Key, and schedules repeat.
    let down = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_LEFT_ARROW, 0, "", "")));
    let attempt = match down.as_slice() {
        [
            Effect::Key { key, pressed: true, repeat: false },
            Effect::ScheduleKeyRepeat { attempt, secs },
            Effect::StartDisplayLink,
        ] => {
            assert_eq!(key.physical, Some(PhysicalKeyCode::ArrowLeft));
            assert_eq!(*secs, KEY_REPEAT_DELAY_SECS);
            *attempt
        }
        other => panic!("unexpected KeyDown effects: {other:?}"),
    };

    // Settle frame so link stops; KeyRepeatTimer emits repeated Key + re-arms + wakes link.
    let _ = collect(&mut s, Event::frame_done(false, None));
    let rep = collect(&mut s, Event::KeyRepeatTimer(attempt));
    let attempt2 = match rep.as_slice() {
        [
            Effect::Key { key, pressed: true, repeat: true },
            Effect::ScheduleKeyRepeat { attempt, secs },
            Effect::StartDisplayLink,
        ] => {
            assert_eq!(key.physical, Some(PhysicalKeyCode::ArrowLeft));
            assert_eq!(*secs, KEY_REPEAT_INTERVAL_SECS);
            *attempt
        }
        other => panic!("unexpected KeyRepeatTimer effects: {other:?}"),
    };

    // KeyChanged with new modifier flags stops repeat and emits ModifiersChanged.
    let mod_fx = collect(&mut s, Event::KeyChanged(raw(HID_KEYBOARD_LEFT_ARROW, UI_KEY_MODIFIER_SHIFT, "", "")));
    assert_eq!(
        mod_fx,
        vec![Effect::ModifiersChanged {
            mods: Mods { shift: true, ..Mods::default() },
            modifier_state: KeyModifierState::default(),
        }]
    );
    assert!(collect(&mut s, Event::KeyRepeatTimer(attempt2)).is_empty());

    // Backgrounding while keys/modifiers are held cancels repeat and emits KeysLost before
    // StopDisplayLink and the lifecycle transitions (focus, visibility, background cache trim).
    let bg = collect(&mut s, Event::Backgrounded);
    assert_eq!(
        bg,
        vec![
            Effect::KeysLost,
            Effect::StopDisplayLink,
            Effect::SetActive(false),
            Effect::SetVisible(false),
            Effect::TrimMemory {
                all: true,
                memory_warning: false,
            },
        ]
    );
    assert_eq!(s.key_repeat, RepeatState::Idle);
    assert_eq!(s.last_mods, Mods::default());

    // KeyDown while backgrounded is ignored completely.
    assert!(collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_A, 0, "a", "a"))).is_empty());

    // Foregrounding + KeyUp of a key emits release and clears held state.
    let _ = collect(&mut s, Event::Foregrounded);
    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_A, 0, "a", "a")));
    let up = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_A, 0, "a", "a")));
    assert!(matches!(up.as_slice(), [Effect::Key { pressed: false, repeat: false, .. }]));
    assert_eq!(s.key_repeat, RepeatState::Idle);

    // Backgrounding after all keys were cleanly released emits NO spurious KeysLost.
    let bg_clean = collect(&mut s, Event::Backgrounded);
    assert_eq!(
        bg_clean,
        vec![
            Effect::StopDisplayLink,
            Effect::SetVisible(false),
            Effect::TrimMemory {
                all: true,
                memory_warning: false,
            },
        ]
    );
}

#[test]
fn runtime_text_input_handles_ios_mapped_arrows_backspace_repeat_and_cmd_a() {
    struct EditorState {
        edit: TextEdit,
        repeats: usize,
    }

    fn view(s: &EditorState, _cx: &mut Cx<EditorState>) -> El {
        col().size(400.0, 200.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("editor")
                .size(300.0, 40.0)
                .on_edit(|st: &mut EditorState| &mut st.edit)
                .on_input_key(|st: &mut EditorState, _ev, tx| {
                    if tx.key_repeat() {
                        st.repeats += 1;
                    }
                    false
                }),
        )
    }

    let mut edit = TextEdit::new("hello");
    edit.focused = true;
    edit.anchor = 5;
    edit.focus = 5;
    let mut rt = Runtime::new(
        EditorState { edit, repeats: 0 },
        view,
        (400.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    // Mapped hardware Left arrow (initial + repeated) moves caret from 5 -> 4 -> 3.
    let left = map_ui_key(&raw(HID_KEYBOARD_LEFT_ARROW, 0, "", ""), true).unwrap();
    rt.physical_key_input(
        crate::PhysicalInput::Key {
            key: left.physical.unwrap(),
            mods: left.mods,
            pressed: true,
            repeat: false,
            text: left.text.clone(),
            consumed_mods: left.consumed_mods,
        },
        left.logical.clone().unwrap(),
        left.base,
    );
    rt.physical_key_input(
        crate::PhysicalInput::Key {
            key: left.physical.unwrap(),
            mods: left.mods,
            pressed: true,
            repeat: true,
            text: left.text,
            consumed_mods: left.consumed_mods,
        },
        left.logical.unwrap(),
        left.base,
    );
    rt.frame(0.0);
    assert_eq!(rt.state.edit.focus, 3);
    assert_eq!(rt.state.repeats, 1);

    // Mapped hardware Backspace deletes 'l' at byte 2 -> "helo".
    let bs = map_ui_key(&raw(HID_KEYBOARD_DELETE_OR_BACKSPACE, 0, "", ""), true).unwrap();
    rt.physical_key_input(
        crate::PhysicalInput::Key {
            key: bs.physical.unwrap(),
            mods: bs.mods,
            pressed: true,
            repeat: false,
            text: bs.text,
            consumed_mods: bs.consumed_mods,
        },
        bs.logical.unwrap(),
        bs.base,
    );
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "helo");
    assert_eq!(rt.state.edit.focus, 2);

    // Mapped ⌘A produces Key::Command('a') with cmd+logo; feeding the command selects all text.
    let cmd_a = map_ui_key(&raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_COMMAND, "a", "a"), true).unwrap();
    let ev = cmd_a.logical.unwrap();
    assert_eq!(ev.key, Key::Command('a'));
    assert!(ev.mods.cmd && ev.mods.logo && !ev.mods.ctrl);
    // On non-Apple test hosts `held()` folds `cmd` into `ctrl`, so pass bare `cmd: true`
    // (on iOS/macOS `ev.mods` itself resolves to PRIMARY alone via `held()`).
    let host_ev = KeyEvent {
        key: ev.key.clone(),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    };
    rt.key(host_ev);
    rt.frame(0.0);
    assert_eq!(rt.state.edit.selected(), "helo");
}

#[test]
fn uipress_type_fallback_maps_directional_select_menu_and_skips_media() {
    let cases = [
        (UI_PRESS_TYPE_UP_ARROW, Key::Up),
        (UI_PRESS_TYPE_DOWN_ARROW, Key::Down),
        (UI_PRESS_TYPE_LEFT_ARROW, Key::Left),
        (UI_PRESS_TYPE_RIGHT_ARROW, Key::Right),
        (UI_PRESS_TYPE_SELECT, Key::Enter),
        (UI_PRESS_TYPE_MENU, Key::Escape),
        (UI_PRESS_TYPE_PAGE_UP, Key::PageUp),
        (UI_PRESS_TYPE_PAGE_DOWN, Key::PageDown),
    ];
    for (press_type, expected) in cases {
        let raw = raw_ui_key_from_press_type(press_type)
            .unwrap_or_else(|| panic!("press_type {press_type} should map"));
        let mapped = map_ui_key(&raw, true).expect("synthetic RawUiKey should map");
        assert_eq!(mapped.logical.expect("logical key").key, expected, "press_type {press_type}");
        assert_eq!(mapped.mods, Mods::default());
    }
    assert_eq!(raw_ui_key_from_press_type(UI_PRESS_TYPE_PLAY_PAUSE), None);
    assert_eq!(raw_ui_key_from_press_type(999), None);
}

#[test]
fn option_as_alt_applies_covers_modes_sides_flags_and_exclusions() {
    let none = Mods::default();
    let alt = Mods { alt: true, ..none };
    let ctrl_alt = Mods { ctrl: true, alt: true, ..none };
    let cmd_alt = Mods { cmd: true, logo: true, alt: true, ..none };

    let mut held = HeldKeys::default();
    assert!(!held.held_alt().has_left());
    assert!(!held.held_alt().has_right());

    // Without Alt, or whenever Ctrl or Cmd is also held, no mode applies.
    for mode in [OptionAsAlt::None, OptionAsAlt::Left, OptionAsAlt::Right, OptionAsAlt::Both] {
        for mods in [none, ctrl_alt, cmd_alt] {
            assert!(!option_as_alt_applies(mode, mods, NX_DEVICELALTKEYMASK | NX_DEVICERALTKEYMASK, held.held_alt()));
        }
    }

    // Track left, right, and both Option keys via HID usage.
    held.press(HID_KEYBOARD_LEFT_ALT, alt);
    let left_only = held.held_alt();
    assert!(left_only.has_left() && !left_only.has_right());
    assert!(!option_as_alt_applies(OptionAsAlt::None, alt, 0, left_only));
    assert!(option_as_alt_applies(OptionAsAlt::Left, alt, 0, left_only));
    assert!(!option_as_alt_applies(OptionAsAlt::Right, alt, 0, left_only));
    assert!(option_as_alt_applies(OptionAsAlt::Both, alt, 0, left_only));

    held.press(HID_KEYBOARD_RIGHT_ALT, alt);
    let both = held.held_alt();
    assert!(both.has_left() && both.has_right());
    assert!(option_as_alt_applies(OptionAsAlt::Left, alt, 0, both));
    assert!(option_as_alt_applies(OptionAsAlt::Right, alt, 0, both));

    // Releasing left while right remains held preserves only right.
    held.release(HID_KEYBOARD_LEFT_ALT, alt);
    let right_only = held.held_alt();
    assert!(!right_only.has_left() && right_only.has_right());
    assert!(!option_as_alt_applies(OptionAsAlt::Left, alt, 0, right_only));
    assert!(option_as_alt_applies(OptionAsAlt::Right, alt, 0, right_only));

    // Device-dependent modifier flag bits act as fallback when HeldAlt is empty.
    held.note_mods(none);
    assert_eq!(held.held_alt(), HeldAlt::default());
    assert!(option_as_alt_applies(OptionAsAlt::Left, alt, NX_DEVICELALTKEYMASK, HeldAlt::default()));
    assert!(!option_as_alt_applies(OptionAsAlt::Left, alt, NX_DEVICERALTKEYMASK, HeldAlt::default()));
    assert!(option_as_alt_applies(OptionAsAlt::Right, alt, NX_DEVICERALTKEYMASK, HeldAlt::default()));
    assert!(!option_as_alt_applies(OptionAsAlt::Right, alt, NX_DEVICELALTKEYMASK, HeldAlt::default()));
    assert!(option_as_alt_applies(OptionAsAlt::Both, alt, 0, HeldAlt::default()));

    // `clear_any` drops tracked Option bits and reports prior state.
    held.press(HID_KEYBOARD_LEFT_ALT, alt);
    assert!(held.clear_any());
    assert_eq!(held.held_alt(), HeldAlt::default());
    assert!(!held.clear_any());
}

#[test]
fn option_as_alt_maps_letters_shifted_caps_space_and_us_dead_keys() {
    let alt_mods = Mods { alt: true, ..Mods::default() };
    let alt_shift = Mods { alt: true, shift: true, ..Mods::default() };

    // ⌥A -> "å" when off, "a" with alt unconsumed when on (and text=None on release).
    let raw_a = raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", "a");
    let off_a = map_ui_key_with_option_as_alt(&raw_a, true, false).unwrap();
    assert_eq!(off_a.logical.as_ref().map(|e| &e.key), Some(&Key::Text("å".into())));
    assert_eq!(off_a.consumed_mods, alt_mods);

    let on_a = map_ui_key_with_option_as_alt(&raw_a, true, true).unwrap();
    assert_eq!(on_a.logical, Some(KeyEvent { key: Key::Text("a".into()), mods: alt_mods }));
    assert_eq!(on_a.text.as_deref(), Some("a"));
    assert_eq!(on_a.base, Some('a'));
    assert_eq!(on_a.consumed_mods, Mods::default());
    assert!(on_a.repeats);

    let up_a = map_ui_key_with_option_as_alt(&raw_a, false, true).unwrap();
    assert_eq!(up_a.logical, Some(KeyEvent { key: Key::Text("a".into()), mods: alt_mods }));
    assert_eq!(up_a.text, None);

    // ⌥⇧A and CapsLock+⌥A uppercase alphabetic base keys without consuming alt.
    let raw_shift_a = raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE | UI_KEY_MODIFIER_SHIFT, "Å", "a");
    let on_shift_a = map_ui_key_with_option_as_alt(&raw_shift_a, true, true).unwrap();
    assert_eq!(on_shift_a.logical, Some(KeyEvent { key: Key::Text("A".into()), mods: alt_shift }));
    assert_eq!(on_shift_a.text.as_deref(), Some("A"));
    assert_eq!(on_shift_a.base, Some('a'));
    assert_eq!(on_shift_a.consumed_mods, Mods { shift: true, ..Mods::default() });
    assert!(on_shift_a.repeats);

    let raw_caps_a = raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE | UI_KEY_MODIFIER_ALPHA_SHIFT, "å", "a");
    let on_caps_a = map_ui_key_with_option_as_alt(&raw_caps_a, true, true).unwrap();
    assert_eq!(on_caps_a.logical, Some(KeyEvent { key: Key::Text("A".into()), mods: alt_mods }));

    // Empty `characters_ignoring_modifiers` falls back to US physical key (and uppercases with Shift).
    let fb_a = map_ui_key_with_option_as_alt(&raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", ""), true, true).unwrap();
    assert_eq!(fb_a.logical, Some(KeyEvent { key: Key::Text("a".into()), mods: alt_mods }));
    let fb_shift_a = map_ui_key_with_option_as_alt(&raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE | UI_KEY_MODIFIER_SHIFT, "Å", ""), true, true).unwrap();
    assert_eq!(fb_shift_a.logical, Some(KeyEvent { key: Key::Text("A".into()), mods: alt_shift }));

    // Non-alphabetic keys stay unmodified when Shift is held.
    let raw_shift_1 = raw(HID_KEYBOARD_1, UI_KEY_MODIFIER_ALTERNATE | UI_KEY_MODIFIER_SHIFT, "⁄", "1");
    let on_shift_1 = map_ui_key_with_option_as_alt(&raw_shift_1, true, true).unwrap();
    assert_eq!(on_shift_1.logical, Some(KeyEvent { key: Key::Text("1".into()), mods: alt_shift }));
    assert_eq!(on_shift_1.consumed_mods, Mods::default());

    // All 5 US Option dead keys (⌥E, ⌥U, ⌥I, ⌥N, ⌥`) become repeatable base keys when active.
    let dead_keys = [
        (HID_KEYBOARD_A + 4, PhysicalKeyCode::KeyE, "e"),
        (HID_KEYBOARD_A + 20, PhysicalKeyCode::KeyU, "u"),
        (HID_KEYBOARD_A + 8, PhysicalKeyCode::KeyI, "i"),
        (HID_KEYBOARD_A + 13, PhysicalKeyCode::KeyN, "n"),
        (HID_KEYBOARD_GRAVE_ACCENT, PhysicalKeyCode::Backquote, "`"),
    ];
    for (hid, phys, expected) in dead_keys {
        let r = raw(hid, UI_KEY_MODIFIER_ALTERNATE, "", expected);
        let off = map_ui_key_with_option_as_alt(&r, true, false).unwrap();
        assert_eq!(off.physical, Some(phys));
        assert_eq!(off.logical, None);
        assert_eq!(off.text, None);
        assert!(!off.repeats);

        let on = map_ui_key_with_option_as_alt(&r, true, true).unwrap();
        assert_eq!(on.physical, Some(phys));
        assert_eq!(on.logical, Some(KeyEvent { key: Key::Text(expected.into()), mods: alt_mods }));
        assert_eq!(on.text.as_deref(), Some(expected));
        assert_eq!(on.consumed_mods, Mods::default());
        assert!(on.repeats);
    }

    // ⌥Space emits " " without consuming alt instead of NBSP.
    let raw_space = raw(HID_KEYBOARD_SPACEBAR, UI_KEY_MODIFIER_ALTERNATE, "\u{00a0}", " ");
    let on_space = map_ui_key_with_option_as_alt(&raw_space, true, true).unwrap();
    assert_eq!(on_space.logical, Some(KeyEvent { key: Key::Text(" ".into()), mods: alt_mods }));
    assert_eq!(on_space.text.as_deref(), Some(" "));
    assert_eq!(on_space.consumed_mods, Mods::default());
    assert!(on_space.repeats);
}

#[test]
fn machine_option_as_alt_left_right_isolation_exclusions_and_held_state() {
    let key_from = |fx: Vec<Effect>| -> MappedKey {
        fx.into_iter()
            .find_map(|e| match e {
                Effect::Key { key, .. } => Some(key),
                _ => None,
            })
            .expect("expected Effect::Key")
    };
    let mut s = attached_state();
    assert_eq!(s.option_as_alt, OptionAsAlt::None);
    assert!(!s.is_option_as_alt_held());

    // Mode `None`: Option keeps composing and `is_option_as_alt_held` stays false.
    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_LEFT_ALT, UI_KEY_MODIFIER_ALTERNATE, "", "")));
    assert!(!s.is_option_as_alt_held());
    let k = key_from(collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", "a"))));
    assert_eq!(k.logical.unwrap().key, Key::Text("å".into()));
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", "a")));
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_LEFT_ALT, 0, "", "")));

    // Mode `Left`: left Option acts as Alt, right Option keeps composing.
    s.option_as_alt = OptionAsAlt::Left;
    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_LEFT_ALT, UI_KEY_MODIFIER_ALTERNATE, "", "")));
    assert!(s.is_option_as_alt_held());
    let kd = key_from(collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", "a"))));
    assert_eq!(kd.logical.unwrap().key, Key::Text("a".into()));
    let ku = key_from(collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", "a"))));
    assert_eq!(ku.logical.unwrap().key, Key::Text("a".into()));
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_LEFT_ALT, 0, "", "")));
    assert!(!s.is_option_as_alt_held());

    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_RIGHT_ALT, UI_KEY_MODIFIER_ALTERNATE, "", "")));
    assert!(!s.is_option_as_alt_held());
    let rk = key_from(collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", "a"))));
    assert_eq!(rk.logical.unwrap().key, Key::Text("å".into()));
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", "a")));
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_RIGHT_ALT, 0, "", "")));

    // Mode `Right`: right Option acts as Alt, left Option keeps composing.
    s.option_as_alt = OptionAsAlt::Right;
    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_LEFT_ALT, UI_KEY_MODIFIER_ALTERNATE, "", "")));
    assert!(!s.is_option_as_alt_held());
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_LEFT_ALT, 0, "", "")));
    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_RIGHT_ALT, UI_KEY_MODIFIER_ALTERNATE, "", "")));
    assert!(s.is_option_as_alt_held());
    let rk2 = key_from(collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", "a"))));
    assert_eq!(rk2.logical.unwrap().key, Key::Text("a".into()));
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_ALTERNATE, "å", "a")));
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_RIGHT_ALT, 0, "", "")));
    assert!(!s.is_option_as_alt_held());

    // Mode `Both`: Ctrl+Option and Cmd+Option stay excluded; Backgrounded resets on KeysLost.
    s.option_as_alt = OptionAsAlt::Both;
    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_LEFT_ALT, UI_KEY_MODIFIER_ALTERNATE, "", "")));
    assert!(s.is_option_as_alt_held());
    let ctrl_k = key_from(collect(
        &mut s,
        Event::KeyDown(raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_CONTROL | UI_KEY_MODIFIER_ALTERNATE, "\x01", "a")),
    ));
    assert!(!s.is_option_as_alt_held());
    assert!(ctrl_k.mods.ctrl && ctrl_k.mods.alt);
    let cmd_k = key_from(collect(
        &mut s,
        Event::KeyDown(raw(HID_KEYBOARD_A, UI_KEY_MODIFIER_COMMAND | UI_KEY_MODIFIER_ALTERNATE, "å", "a")),
    ));
    assert!(!s.is_option_as_alt_held());
    assert_eq!(cmd_k.logical.unwrap().key, Key::Command('a'));

    let _ = collect(&mut s, Event::KeyChanged(raw(HID_KEYBOARD_LEFT_ALT, UI_KEY_MODIFIER_ALTERNATE, "", "")));
    assert!(s.is_option_as_alt_held());
    let bg = collect(&mut s, Event::Backgrounded);
    assert!(bg.contains(&Effect::KeysLost));
    assert!(!s.is_option_as_alt_held());
    assert_eq!(s.option_as_alt, OptionAsAlt::None);

    // Holding both Option keys in `Left` mode drops `is_option_as_alt_held` when left releases,
    // and `WindowDetached` resets both held state and `option_as_alt`.
    let _ = collect(&mut s, Event::Foregrounded);
    s.option_as_alt = OptionAsAlt::Left;
    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_LEFT_ALT, UI_KEY_MODIFIER_ALTERNATE, "", "")));
    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_RIGHT_ALT, UI_KEY_MODIFIER_ALTERNATE, "", "")));
    assert!(s.is_option_as_alt_held());
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_LEFT_ALT, UI_KEY_MODIFIER_ALTERNATE, "", "")));
    assert!(!s.is_option_as_alt_held());
    let _ = collect(&mut s, Event::WindowDetached);
    assert_eq!(s.option_as_alt, OptionAsAlt::None);
    assert!(!s.is_option_as_alt_held());
}

#[test]
fn option_as_alt_fallback_flags_press_without_alt_and_caps_us_fallback() {
    // `HeldKeys::press` with `!mods.alt` clears any stale side bits without setting the HID side.
    let none = Mods::default();
    let alt = Mods { alt: true, ..none };
    let mut held = HeldKeys::default();
    held.press(HID_KEYBOARD_LEFT_ALT, none);
    held.press(HID_KEYBOARD_RIGHT_ALT, none);
    assert_eq!(held.held_alt(), HeldAlt::default());
    held.press(HID_KEYBOARD_LEFT_ALT, alt);
    held.press(HID_KEYBOARD_RIGHT_ALT, none);
    assert_eq!(held.held_alt(), HeldAlt::default());

    // `is_option_as_alt_held` persists `0x20`/`0x40` side bits across `KeyDown`, `KeyChanged`, and
    // `KeyUp` even without standalone Option HID events, and clears when `!mods.alt` or detached.
    let mut s = attached_state();
    assert_eq!(s.last_modifier_flags, 0);
    s.option_as_alt = OptionAsAlt::Left;
    let left_flags = UI_KEY_MODIFIER_ALTERNATE | NX_DEVICELALTKEYMASK;
    let right_flags = UI_KEY_MODIFIER_ALTERNATE | NX_DEVICERALTKEYMASK;

    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_A, left_flags, "å", "a")));
    assert_eq!(s.held_keys.held_alt(), HeldAlt::default());
    assert_eq!(s.last_modifier_flags, left_flags);
    assert!(s.is_option_as_alt_held());
    s.option_as_alt = OptionAsAlt::Right;
    assert!(!s.is_option_as_alt_held());

    // Switching side bit on `KeyChanged` while `mods.alt` stays set updates `last_modifier_flags`.
    let _ = collect(&mut s, Event::KeyChanged(raw(HID_KEYBOARD_A, right_flags, "", "")));
    assert_eq!(s.last_modifier_flags, right_flags);
    assert!(s.is_option_as_alt_held());
    s.option_as_alt = OptionAsAlt::Left;
    assert!(!s.is_option_as_alt_held());

    // `KeyUp` updates `last_modifier_flags` while Alt stays set, and clears it when Alt drops.
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_A, left_flags, "å", "a")));
    assert_eq!(s.last_modifier_flags, left_flags);
    assert!(s.is_option_as_alt_held());
    let _ = collect(&mut s, Event::KeyUp(raw(HID_KEYBOARD_A, NX_DEVICELALTKEYMASK, "a", "a")));
    assert_eq!(s.last_modifier_flags, 0);
    assert!(!s.is_option_as_alt_held());

    // `KeyChanged` without Alt and `Backgrounded` (`KeysLost`) clear `last_modifier_flags`.
    let _ = collect(&mut s, Event::KeyChanged(raw(HID_KEYBOARD_A, left_flags, "", "")));
    assert!(s.is_option_as_alt_held());
    let _ = collect(&mut s, Event::KeyChanged(raw(HID_KEYBOARD_A, NX_DEVICELALTKEYMASK, "", "")));
    assert_eq!(s.last_modifier_flags, 0);
    assert!(!s.is_option_as_alt_held());

    let _ = collect(&mut s, Event::KeyDown(raw(HID_KEYBOARD_A, left_flags, "å", "a")));
    assert!(s.is_option_as_alt_held());
    let bg = collect(&mut s, Event::Backgrounded);
    assert!(bg.contains(&Effect::KeysLost));
    assert_eq!(s.last_modifier_flags, 0);
    assert!(!s.is_option_as_alt_held());

    // `us_fallback` uppercases ASCII letters when Caps Lock is active (not only Shift).
    let caps_alt = UI_KEY_MODIFIER_ALTERNATE | UI_KEY_MODIFIER_ALPHA_SHIFT;
    let fb_caps_a = map_ui_key_with_option_as_alt(&raw(HID_KEYBOARD_A, caps_alt, "å", ""), true, true).unwrap();
    assert_eq!(fb_caps_a.logical, Some(KeyEvent { key: Key::Text("A".into()), mods: alt }));
    assert_eq!(fb_caps_a.text.as_deref(), Some("A"));
    let fb_caps_1 = map_ui_key_with_option_as_alt(&raw(HID_KEYBOARD_1, caps_alt, "⁄", ""), true, true).unwrap();
    assert_eq!(fb_caps_1.logical, Some(KeyEvent { key: Key::Text("1".into()), mods: alt }));
}

#[cfg(not(target_os = "android"))]
#[test]
fn frame_summary_forwards_ime_option_as_alt_only_when_ime_active() {
    use crate::platform::embed_frame::{FrameSummary, missed_after_step};

    #[derive(Default)]
    struct Terminal {
        caret: bool,
        mode: OptionAsAlt,
    }
    fn view(s: &Terminal, _: &mut Cx<Terminal>) -> El {
        col().size(200.0, 100.0).children(s.caret.then(|| {
            crate::el()
                .key("caret")
                .absolute(40.0, 20.0)
                .size(2.0, 18.0)
                .ime_cursor()
                .ime_option_as_alt_mode(s.mode)
        }))
    }

    assert_eq!(FrameSummary::default().ime_option_as_alt, OptionAsAlt::None);
    let mut rt = Runtime::new(
        Terminal { caret: true, mode: OptionAsAlt::Left },
        view,
        (200.0, 100.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    assert_eq!(
        missed_after_step(rt.core(), crate::time::now(), false, false).ime_option_as_alt,
        OptionAsAlt::Left
    );
    rt.update(|s, _| { s.caret = false; });
    rt.frame(0.0);
    assert_eq!(
        missed_after_step(rt.core(), crate::time::now(), false, false).ime_option_as_alt,
        OptionAsAlt::None
    );
}