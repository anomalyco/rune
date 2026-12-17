use rune::{
    Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode as Code, Runtime,
    ShortcutError, col, el, text,
};

use super::*;

fn key_input(key: Code, mods: Mods, pressed: bool, repeat: bool) -> PhysicalInput {
    PhysicalInput::Key {
        key,
        mods,
        pressed,
        repeat,
        text: None,
        consumed_mods: Mods::default(),
    }
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

#[test]
fn state_machine_capture_preview_refusal_cancel_and_swallow() {
    let initial = "ctrl+k".parse().unwrap();
    let mut st = ShortcutRecorderState::new(Some(initial));
    assert!(!st.is_recording());
    assert_eq!(st.shortcut().unwrap().to_string(), "ctrl+k");

    // Idle ignores keys and FocusLost.
    assert_eq!(st.step_physical(&key_input(Code::KeyA, Mods::default(), true, false), false, false), ShortcutStep::Pass);
    assert_eq!(st.step_physical(&PhysicalInput::FocusLost, false, false), ShortcutStep::Pass);

    st.begin();
    assert!(st.is_recording());
    assert!(st.keycaps().is_empty());

    // Held modifiers preview.
    let mods = Mods { ctrl: true, shift: true, ..Mods::default() };
    assert_eq!(st.step_physical(&PhysicalInput::Modifiers(mods), false, false), ShortcutStep::Consumed);
    assert_eq!(st.held_modifiers(), mods);
    assert_eq!(st.keycaps().len(), 2);

    // Unmodified chord rejected locally when allow_unmodified = false.
    assert_eq!(st.step_physical(&key_input(Code::KeyA, Mods::default(), true, false), false, false), ShortcutStep::Consumed);
    assert!(st.is_recording());
    assert!(matches!(st.error(), Some(ShortcutError::InvalidAccelerator(_))));
    assert!(st.refused().is_some());
    assert!(!st.keycaps().is_empty());

    // Repeat and release of finishing key swallowed.
    assert_eq!(st.step_physical(&key_input(Code::KeyA, Mods::default(), true, true), false, false), ShortcutStep::Consumed);
    assert_eq!(st.step_physical(&key_input(Code::KeyA, Mods::default(), false, false), false, false), ShortcutStep::Consumed);

    // Pressing a new modifier clears the refusal.
    assert_eq!(
        st.step_physical(&PhysicalInput::Modifiers(Mods { ctrl: true, ..Mods::default() }), false, false),
        ShortcutStep::Consumed
    );
    assert!(st.error().is_none());
    assert!(st.refused().is_none());

    // Unmodified chord proposed when allow_unmodified = true.
    let proposed = st.step_physical(&key_input(Code::KeyA, Mods::default(), true, false), false, true);
    assert!(matches!(proposed, ShortcutStep::Propose(Some(_))));
    if let ShortcutStep::Propose(next) = proposed {
        st.finish_change(next, Err(ShortcutError::Conflict));
    }
    assert_eq!(st.error(), Some(&ShortcutError::Conflict));
    assert_eq!(st.shortcut().unwrap().to_string(), "ctrl+k");
    assert!(st.is_recording());

    // Escape cancels and swallows its own release.
    assert_eq!(st.step_physical(&key_input(Code::Escape, Mods::default(), true, false), false, false), ShortcutStep::Consumed);
    assert!(!st.is_recording());
    assert!(st.error().is_none());
    assert_eq!(st.step_physical(&key_input(Code::Escape, Mods::default(), false, false), false, false), ShortcutStep::Consumed);
    assert_eq!(st.step_physical(&key_input(Code::Escape, Mods::default(), true, false), false, false), ShortcutStep::Pass);
}

#[test]
fn unchanged_chord_skips_unless_marked_unregistered_and_backspace_clears() {
    let initial = "ctrl+k".parse().unwrap();
    let mut st = ShortcutRecorderState::new(Some(initial));
    let ctrl = Mods { ctrl: true, ..Mods::default() };

    st.begin();
    assert_eq!(st.step_physical(&key_input(Code::KeyK, ctrl, true, false), false, false), ShortcutStep::Consumed);
    assert!(!st.is_recording());
    assert_eq!(st.step_physical(&key_input(Code::KeyK, ctrl, false, false), false, false), ShortcutStep::Consumed);

    st.mark_unregistered();
    st.begin();
    let step = st.step_physical(&key_input(Code::KeyK, ctrl, true, false), false, false);
    assert!(matches!(step, ShortcutStep::Propose(Some(_))));
    if let ShortcutStep::Propose(next) = step {
        st.finish_change(next, Ok(()));
    }
    assert!(!st.is_recording());
    assert_eq!(st.step_physical(&key_input(Code::KeyK, ctrl, false, false), false, false), ShortcutStep::Consumed);

    // Backspace proposes None (clear).
    st.begin();
    assert_eq!(st.step_physical(&key_input(Code::Backspace, Mods::default(), true, false), false, false), ShortcutStep::Propose(None));
    st.finish_change(None, Ok(()));
    assert!(st.shortcut().is_none());
    assert!(!st.is_recording());
}

#[test]
fn disabled_passes_keys_but_focus_lost_still_cancels() {
    let mut st = ShortcutRecorderState::new(None);
    st.begin();
    assert_eq!(
        st.step_physical(&key_input(Code::KeyQ, Mods { ctrl: true, ..Mods::default() }, true, false), true, false),
        ShortcutStep::Pass
    );
    assert!(st.is_recording());
    assert_eq!(st.step_physical(&PhysicalInput::FocusLost, true, false), ShortcutStep::Consumed);
    assert!(!st.is_recording());
}

#[test]
fn error_messages_cover_all_variants() {
    let ctrl_k: rune::Shortcut = "ctrl+k".parse().unwrap();
    let plain_a: rune::Shortcut = "a".parse().unwrap();
    assert!(shortcut_error_message(&ShortcutError::Conflict, Some(&ctrl_k)).contains("already in use"));
    assert!(shortcut_error_message(&ShortcutError::Unsupported, Some(&ctrl_k)).contains("doesn't support"));
    assert!(shortcut_error_message(&ShortcutError::PermissionDenied, Some(&ctrl_k)).contains("declined"));
    assert!(shortcut_error_message(&ShortcutError::InvalidAccelerator("no mod".into()), Some(&plain_a)).contains("Add "));
    assert_eq!(
        shortcut_error_message(&ShortcutError::InvalidAccelerator("bad".into()), None),
        "That key can't be part of a shortcut."
    );
    assert_eq!(
        shortcut_error_message(&ShortcutError::Conflict, None),
        "The shortcut couldn't be cleared."
    );
}

#[test]
fn runtime_headless_shortcut_recorder_aria_and_capture() {
    struct App {
        named: ShortcutRecorderState,
        plain: ShortcutRecorderState,
        disabled: bool,
        reject: bool,
        changes: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut root = col().size(320.0, 160.0);
        let named = ShortcutRecorder::new("named", &s.named, el().size(200.0, 32.0), |s: &mut App| &mut s.named)
            .label("Show window")
            .disabled(s.disabled)
            .on_change(|s, _, _| {
                s.changes += 1;
                if s.reject { Err(ShortcutError::Conflict) } else { Ok(()) }
            })
            .build();
        let plain = ShortcutRecorder::new("plain", &s.plain, el().size(200.0, 32.0), |s: &mut App| &mut s.plain)
            .disabled(true)
            .build();
        root = root.child(named).child(plain);
        if let Some(err) = s.named.error() {
            root = root.child(ShortcutRecorder::<App>::error_alert(text(shortcut_error_message(err, s.named.refused()))));
        }
        root
    }

    let mut rt = Runtime::new(
        App {
            named: ShortcutRecorderState::new(None),
            plain: ShortcutRecorderState::new(None),
            disabled: false,
            reject: false,
            changes: 0,
        },
        view,
        (320.0, 160.0),
        Env { system_dark: true, scale: 1.0 },
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    let named = find_a11y(&tree, "named").unwrap();
    assert_eq!(named["role"], "button");
    assert_eq!(named["name"], "Show window");
    assert_eq!(named["value"], DEFAULT_PLACEHOLDER);
    assert!(named["description"].is_null());

    let plain = find_a11y(&tree, "plain").unwrap();
    assert_eq!(plain["role"], "button");
    assert_eq!(plain["name"], DEFAULT_PLACEHOLDER);
    assert!(has_state(plain, "disabled"));

    // Click to start recording -> recording placeholder + description appear.
    let (x, y) = rt.find("named").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(rt.state.named.is_recording());
    let tree = rt.accessibility_json();
    let named = find_a11y(&tree, "named").unwrap();
    assert_eq!(named["value"], DEFAULT_RECORDING_PLACEHOLDER);
    assert_eq!(named["description"], DEFAULT_RECORDING_DESCRIPTION);

    // Reject a chord -> alert element mounts with role alert.
    rt.state.reject = true;
    rt.physical_input(key_input(Code::KeyJ, Mods { ctrl: true, ..Mods::default() }, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.changes, 1);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "error").unwrap()["role"], "alert");

    // Accept a chord -> commits and leaves recording mode.
    rt.state.reject = false;
    rt.physical_input(key_input(Code::KeyQ, Mods { ctrl: true, ..Mods::default() }, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.named.shortcut().unwrap().to_string(), "ctrl+q");
    assert!(!rt.state.named.is_recording());
    assert_eq!(rt.state.changes, 2);

    // Repeat is swallowed.
    rt.physical_input(key_input(Code::KeyQ, Mods::default(), true, true));
    rt.frame(0.0);
    assert_eq!(rt.state.changes, 2);

    // Keyboard activation with Space works too.
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.named.is_recording());

    // Disabling then FocusLost cancels cleanly.
    rt.state.disabled = true;
    rt.frame(0.0);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert!(!rt.state.named.is_recording());
}

#[test]
fn erased_shortcut_recorder_with_optional_lens_matches_state() {
    use std::mem::size_of;
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<Tx>() <= 400);

    #[derive(Default)]
    struct App {
        rec: ShortcutRecorderState,
        changes: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let lens: OptionalLens<ShortcutRecorderState> =
            Rc::new(pin_opt_lens(|s| s.cast::<App>().map(|a| &mut a.rec)));
        let change: ShortcutChangeHandler = Rc::new(|s, _, _| {
            if let Some(a) = s.cast::<App>() {
                a.changes += 1;
            }
            Ok(())
        });
        ErasedShortcutRecorder::with_optional_lens("rec", &s.rec, el().size(200.0, 32.0), lens)
            .label("Quick open")
            .on_change_handler(change)
            .build()
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 80.0), Env { system_dark: false, scale: 1.0 });
    rt.frame(0.0);

    let (x, y) = rt.find("rec").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(rt.state.rec.is_recording());

    rt.physical_input(key_input(Code::KeyK, Mods { ctrl: true, ..Mods::default() }, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.rec.shortcut().unwrap().to_string(), "ctrl+k");
    assert!(!rt.state.rec.is_recording());
    assert_eq!(rt.state.changes, 1);
}

#[test]
fn erased_shortcut_recorder_with_optional_lens_skips_mismatched_state() {
    use std::cell::Cell;

    struct Expected {
        rec: ShortcutRecorderState,
    }
    struct Wrong {
        disabled: bool,
        fallback_hits: usize,
        change_calls: Rc<Cell<usize>>,
    }

    fn view(s: &Wrong, _: &mut Cx<Wrong>) -> El {
        let lens: OptionalLens<ShortcutRecorderState> =
            Rc::new(pin_opt_lens(|s| s.cast::<Expected>().map(|e| &mut e.rec)));
        let cc = Rc::clone(&s.change_calls);
        let change: ShortcutChangeHandler = Rc::new(move |_, _, _| {
            cc.set(cc.get() + 1);
            Ok(())
        });
        let snapshot = ShortcutRecorderState::new(None);
        ErasedShortcutRecorder::with_optional_lens("rec", &snapshot, el().size(200.0, 32.0), lens)
            .disabled(s.disabled)
            .on_change_handler(change)
            .build()
            .chain_on_physical_input_handler(PhysicalInputHandler::new(|w: &mut Wrong, _, _| {
                w.fallback_hits += 1;
                true
            }))
    }

    let change_calls = Rc::new(Cell::new(0usize));
    let mut rt = Runtime::new(
        Wrong { disabled: false, fallback_hits: 0, change_calls: Rc::clone(&change_calls) },
        view,
        (240.0, 80.0),
        Env { system_dark: false, scale: 1.0 },
    );
    rt.frame(0.0);

    // Click and keyboard activation silently no-op on state mismatch (no panic).
    let (x, y) = rt.find("rec").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(0.0);

    // Physical input declines (`false`) so chained handler still observes it; FocusLost is safe.
    rt.physical_input(key_input(Code::KeyK, Mods { ctrl: true, ..Mods::default() }, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.fallback_hits, 1);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert_eq!(rt.state.fallback_hits, 2);

    // Disabled + FocusLost on mismatched state also declines safely without panicking.
    rt.state.disabled = true;
    rt.frame(0.0);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert_eq!(change_calls.get(), 0);
}

#[test]
fn erased_shortcut_recorder_with_optional_lens_handles_none_and_slot_removal() {
    #[derive(Default)]
    struct App {
        slot: Option<ShortcutRecorderState>,
        changes: usize,
        fallback_hits: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let lens: OptionalLens<ShortcutRecorderState> =
            Rc::new(pin_opt_lens(|s| s.cast::<App>().and_then(|a| a.slot.as_mut())));
        let change: ShortcutChangeHandler = Rc::new(|s, _, _| {
            let a = s.downcast::<App>();
            a.changes += 1;
            // Drop the optional slot mid-proposal so post-change `finish_change` sees `None`.
            a.slot = None;
            Ok(())
        });
        let idle = ShortcutRecorderState::new(None);
        let view_state = s.slot.as_ref().unwrap_or(&idle);
        ErasedShortcutRecorder::with_optional_lens("rec", view_state, el().size(200.0, 32.0), lens)
            .on_change_handler(change)
            .build()
            .chain_on_physical_input_handler(PhysicalInputHandler::new(|a: &mut App, _, _| {
                a.fallback_hits += 1;
                true
            }))
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 80.0), Env { system_dark: false, scale: 1.0 });
    rt.frame(0.0);

    // When lens returns `None`, click no-ops and physical input declines to the chained handler.
    let (x, y) = rt.find("rec").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(rt.state.slot.is_none());
    rt.physical_input(key_input(Code::KeyP, Mods { ctrl: true, ..Mods::default() }, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.fallback_hits, 1);
    assert_eq!(rt.state.changes, 0);

    // Populate slot: click begins capture, chord invokes `on_change` which clears the slot,
    // and post-change `access(s)` returning `None` skips `finish_change` without panicking.
    rt.state.slot = Some(ShortcutRecorderState::new(None));
    rt.frame(0.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(rt.state.slot.as_ref().unwrap().is_recording());

    rt.physical_input(key_input(Code::KeyP, Mods { ctrl: true, ..Mods::default() }, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.changes, 1);
    assert!(rt.state.slot.is_none());
    assert_eq!(rt.state.fallback_hits, 1);
}

#[test]
#[should_panic(expected = "different state type")]
fn erased_shortcut_recorder_new_remains_strict_on_state_mismatch() {
    struct Expected {
        rec: ShortcutRecorderState,
    }
    struct Wrong;

    fn view(_: &Wrong, _: &mut Cx<Wrong>) -> El {
        let strict: Lens<ShortcutRecorderState> =
            Rc::new(crate::pin_lens(|s| &mut s.downcast::<Expected>().rec));
        let snapshot = ShortcutRecorderState::new(None);
        ErasedShortcutRecorder::new("rec", &snapshot, el().size(200.0, 32.0), strict).build()
    }
    let mut rt = Runtime::new(Wrong, view, (240.0, 80.0), Env { system_dark: false, scale: 1.0 });
    rt.frame(0.0);
    let (x, y) = rt.find("rec").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[test]
fn modified_escape_and_backspace_record_instead_of_cancelling_or_clearing() {
    let initial: rune::Shortcut = "ctrl+k".parse().unwrap();
    let mut st = ShortcutRecorderState::new(Some(initial));
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };
    let shift = Mods { shift: true, ..Mods::default() };

    // Ctrl+Backspace proposes a chord rather than clearing.
    st.begin();
    let step = st.step_physical(&key_input(Code::Backspace, ctrl, true, false), false, false);
    assert_eq!(step, ShortcutStep::Propose(Some("ctrl+backspace".parse().unwrap())));
    if let ShortcutStep::Propose(next) = step {
        st.finish_change(next, Ok(()));
    }
    assert_eq!(st.shortcut().unwrap().to_string(), "ctrl+backspace");
    assert!(!st.is_recording());
    // Repeat & release of Backspace are swallowed.
    assert_eq!(st.step_physical(&key_input(Code::Backspace, ctrl, true, true), false, false), ShortcutStep::Consumed);
    assert_eq!(st.step_physical(&key_input(Code::Backspace, ctrl, false, false), false, false), ShortcutStep::Consumed);

    // Alt+Escape and Ctrl+Escape propose chords rather than cancelling.
    st.begin();
    let step = st.step_physical(&key_input(Code::Escape, alt, true, false), false, false);
    assert_eq!(step, ShortcutStep::Propose(Some("alt+escape".parse().unwrap())));
    if let ShortcutStep::Propose(next) = step {
        st.finish_change(next, Ok(()));
    }
    assert_eq!(st.shortcut().unwrap().to_string(), "alt+escape");
    assert_eq!(st.step_physical(&key_input(Code::Escape, alt, false, false), false, false), ShortcutStep::Consumed);

    st.begin();
    let step = st.step_physical(&key_input(Code::Escape, ctrl, true, false), false, false);
    assert_eq!(step, ShortcutStep::Propose(Some("ctrl+escape".parse().unwrap())));
    if let ShortcutStep::Propose(next) = step {
        st.finish_change(next, Ok(()));
    }
    assert_eq!(st.shortcut().unwrap().to_string(), "ctrl+escape");
    assert_eq!(st.step_physical(&key_input(Code::Escape, ctrl, false, false), false, false), ShortcutStep::Consumed);

    // Shift-only Backspace/Escape flow through from_physical_key -> require_modifier when
    // allow_unmodified = false (refused locally, staying in capture rather than clearing/cancelling).
    st.begin();
    assert_eq!(st.step_physical(&key_input(Code::Backspace, shift, true, false), false, false), ShortcutStep::Consumed);
    assert!(st.is_recording());
    assert_eq!(st.refused().unwrap().to_string(), "shift+backspace");
    assert!(matches!(st.error(), Some(ShortcutError::InvalidAccelerator(_))));
    assert_eq!(st.step_physical(&key_input(Code::Backspace, shift, false, false), false, false), ShortcutStep::Consumed);

    assert_eq!(st.step_physical(&key_input(Code::Escape, shift, true, false), false, false), ShortcutStep::Consumed);
    assert!(st.is_recording());
    assert_eq!(st.refused().unwrap().to_string(), "shift+escape");
    assert!(matches!(st.error(), Some(ShortcutError::InvalidAccelerator(_))));
    assert_eq!(st.step_physical(&key_input(Code::Escape, shift, false, false), false, false), ShortcutStep::Consumed);

    // With allow_unmodified = true, Shift+Backspace and Shift+Escape are proposed.
    assert_eq!(
        st.step_physical(&key_input(Code::Backspace, shift, true, false), false, true),
        ShortcutStep::Propose(Some("shift+backspace".parse().unwrap()))
    );
    assert_eq!(st.step_physical(&key_input(Code::Backspace, shift, false, false), false, true), ShortcutStep::Consumed);
    assert_eq!(
        st.step_physical(&key_input(Code::Escape, shift, true, false), false, true),
        ShortcutStep::Propose(Some("shift+escape".parse().unwrap()))
    );
    assert_eq!(st.step_physical(&key_input(Code::Escape, shift, false, false), false, true), ShortcutStep::Consumed);

    // Bare Escape still cancels; bare Backspace still proposes clear (None).
    assert_eq!(st.step_physical(&key_input(Code::Escape, Mods::default(), true, false), false, false), ShortcutStep::Consumed);
    assert!(!st.is_recording());
    assert_eq!(st.step_physical(&key_input(Code::Escape, Mods::default(), false, false), false, false), ShortcutStep::Consumed);

    st.begin();
    assert_eq!(st.step_physical(&key_input(Code::Backspace, Mods::default(), true, false), false, false), ShortcutStep::Propose(None));
    st.finish_change(None, Ok(()));
    assert!(st.shortcut().is_none());
}

#[test]
fn rejection_variants_state_accessors_and_formatter() {
    let ctrl_k: rune::Shortcut = "ctrl+k".parse().unwrap();
    let ctrl_q: rune::Shortcut = "ctrl+q".parse().unwrap();
    let mut st = ShortcutRecorderState::new(Some(ctrl_k.clone()));

    // From<ShortcutError> conversion.
    let from_err: ShortcutRejection = ShortcutError::Conflict.into();
    assert_eq!(from_err, ShortcutRejection::Error(ShortcutError::Conflict));
    assert_eq!(
        shortcut_rejection_message(&from_err, Some(&ctrl_k)),
        shortcut_error_message(&ShortcutError::Conflict, Some(&ctrl_k))
    );

    // Non-blank custom message is preserved verbatim (for both chord and clear).
    let custom = ShortcutRejection::Message("Cmd+Q is reserved by the OS.".into());
    assert_eq!(shortcut_rejection_message(&custom, Some(&ctrl_q)), "Cmd+Q is reserved by the OS.");
    let clear_msg = ShortcutRejection::Message("A shortcut is required.".into());
    assert_eq!(shortcut_rejection_message(&clear_msg, None), "A shortcut is required.");

    // Blank / whitespace-only custom messages fall back so alerts never render blank.
    assert_eq!(
        shortcut_rejection_message(&ShortcutRejection::Message(String::new()), Some(&ctrl_q)),
        shortcut_error_message(&ShortcutError::InvalidAccelerator(String::new()), Some(&ctrl_q))
    );
    assert_eq!(
        shortcut_rejection_message(&ShortcutRejection::Message("   ".into()), None),
        shortcut_error_message(&ShortcutError::InvalidAccelerator(String::new()), None)
    );

    // finish_validation with Message keeps recording, sets rejection() + refused(), leaves error() None.
    st.begin();
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    assert_eq!(st.step_physical(&key_input(Code::KeyQ, ctrl, true, false), false, false), ShortcutStep::Propose(Some(ctrl_q.clone())));
    st.finish_validation(Some(ctrl_q.clone()), Err(custom.clone()));
    assert!(st.is_recording());
    assert_eq!(st.shortcut(), Some(&ctrl_k));
    assert_eq!(st.refused(), Some(&ctrl_q));
    assert_eq!(st.keycaps(), ctrl_q.keycaps());
    assert_eq!(st.rejection(), Some(&custom));
    assert!(st.error().is_none());

    // Pressing a new modifier clears both rejection() and refused().
    assert_eq!(
        st.step_physical(&PhysicalInput::Modifiers(Mods { alt: true, ..Mods::default() }), false, false),
        ShortcutStep::Consumed
    );
    assert!(st.rejection().is_none());
    assert!(st.refused().is_none());

    // Refused clear with Message preserves old shortcut and sets refused() = None.
    assert_eq!(st.step_physical(&key_input(Code::Backspace, Mods::default(), true, false), false, false), ShortcutStep::Propose(None));
    st.finish_validation(None, Err(clear_msg.clone()));
    assert!(st.is_recording());
    assert_eq!(st.shortcut(), Some(&ctrl_k));
    assert!(st.refused().is_none());
    assert_eq!(st.rejection(), Some(&clear_msg));
    assert!(st.error().is_none());

    // finish_validation with Error exposes both rejection() and error().
    st.finish_validation(Some(ctrl_q.clone()), Err(ShortcutError::PermissionDenied.into()));
    assert_eq!(st.error(), Some(&ShortcutError::PermissionDenied));
    assert_eq!(st.rejection(), Some(&ShortcutRejection::Error(ShortcutError::PermissionDenied)));

    // Ok(()) commits, clears rejection, and exits recording.
    st.finish_validation(Some(ctrl_q.clone()), Ok(()));
    assert!(!st.is_recording());
    assert_eq!(st.shortcut(), Some(&ctrl_q));
    assert!(st.rejection().is_none());
    assert!(st.error().is_none());
}

#[test]
fn lifecycle_hooks_pair_strictly_across_escape_focus_lost_unchanged_and_commit() {
    struct App {
        rec: ShortcutRecorderState,
        disabled: bool,
        reject: bool,
        events: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        ShortcutRecorder::new("rec", &s.rec, el().size(200.0, 32.0), |s: &mut App| &mut s.rec)
            .disabled(s.disabled)
            .on_begin(|s, tx| {
                assert!(s.rec.is_recording());
                tx.wake_at(tx.clock() + 5.0);
                s.events.push("begin");
            })
            .on_cancel(|s, tx| {
                assert!(!s.rec.is_recording());
                assert!(tx.clock().is_finite());
                s.events.push("cancel");
            })
            .on_validate(|s, _, _| {
                if s.reject {
                    s.events.push("reject");
                    Err(ShortcutRejection::Message("Reserved".into()))
                } else {
                    s.events.push("accept");
                    Ok(())
                }
            })
            .build()
    }

    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let mut rt = Runtime::new(
        App {
            rec: ShortcutRecorderState::new(Some("ctrl+k".parse().unwrap())),
            disabled: false,
            reject: false,
            events: Vec::new(),
        },
        view,
        (240.0, 80.0),
        Env { system_dark: false, scale: 1.0 },
    );
    rt.frame(0.0);
    let (x, y) = rt.find("rec").unwrap();
    let click = |rt: &mut Runtime<App>| {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    };

    // FocusLost while Idle does not fire on_cancel.
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert!(rt.state.events.is_empty());

    // Begin -> re-clicking while already Capturing does NOT fire duplicate on_begin.
    click(&mut rt);
    assert_eq!(rt.state.events, ["begin"]);
    click(&mut rt);
    assert_eq!(rt.state.events, ["begin"]);

    // Local refusal (unmodified key) keeps Capturing -> no on_cancel.
    rt.physical_input(key_input(Code::KeyA, Mods::default(), true, false));
    rt.frame(0.0);
    assert!(rt.state.rec.is_recording());
    assert_eq!(rt.state.events, ["begin"]);
    rt.physical_input(key_input(Code::KeyA, Mods::default(), false, false));
    rt.frame(0.0);

    // Re-click clears prior refusal without duplicate on_begin.
    click(&mut rt);
    assert!(rt.state.rec.rejection().is_none());
    assert_eq!(rt.state.events, ["begin"]);

    // Validation rejection keeps Capturing -> no on_cancel.
    rt.state.reject = true;
    rt.physical_input(key_input(Code::KeyQ, ctrl, true, false));
    rt.frame(0.0);
    assert!(rt.state.rec.is_recording());
    assert_eq!(rt.state.events, ["begin", "reject"]);
    rt.physical_input(key_input(Code::KeyQ, ctrl, false, false));
    rt.frame(0.0);

    // Bare Escape cancels -> single on_cancel; release & FocusLost while Swallowing do NOT fire.
    rt.physical_input(key_input(Code::Escape, Mods::default(), true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["begin", "reject", "cancel"]);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["begin", "reject", "cancel"]);

    // Begin -> Escape (now Swallowing) -> clicking while Swallowing fires on_begin.
    click(&mut rt);
    rt.physical_input(key_input(Code::Escape, Mods::default(), true, false));
    rt.frame(0.0);
    click(&mut rt);
    assert_eq!(rt.state.events, ["begin", "reject", "cancel", "begin", "cancel", "begin"]);

    // Unchanged chord (ctrl+k) skips on_validate and fires on_cancel.
    rt.physical_input(key_input(Code::KeyK, ctrl, true, false));
    rt.frame(0.0);
    assert!(!rt.state.rec.is_recording());
    assert_eq!(
        rt.state.events,
        ["begin", "reject", "cancel", "begin", "cancel", "begin", "cancel"]
    );
    rt.physical_input(key_input(Code::KeyK, ctrl, false, false));
    rt.frame(0.0);

    // Accepted change exits Capturing without firing on_cancel.
    rt.state.events.clear();
    rt.state.reject = false;
    click(&mut rt);
    rt.physical_input(key_input(Code::KeyJ, ctrl, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.rec.shortcut().unwrap().to_string(), "ctrl+j");
    assert_eq!(rt.state.events, ["begin", "accept"]);
    rt.physical_input(key_input(Code::KeyJ, ctrl, false, false));
    rt.frame(0.0);

    // Clear via bare Backspace -> accepted; then bare Backspace while already None -> unchanged cancel.
    rt.state.events.clear();
    click(&mut rt);
    rt.physical_input(key_input(Code::Backspace, Mods::default(), true, false));
    rt.frame(0.0);
    assert!(rt.state.rec.shortcut().is_none());
    assert_eq!(rt.state.events, ["begin", "accept"]);
    rt.physical_input(key_input(Code::Backspace, Mods::default(), false, false));
    rt.frame(0.0);

    rt.state.events.clear();
    click(&mut rt);
    rt.physical_input(key_input(Code::Backspace, Mods::default(), true, false));
    rt.frame(0.0);
    assert!(!rt.state.rec.is_recording());
    assert_eq!(rt.state.events, ["begin", "cancel"]);
    rt.physical_input(key_input(Code::Backspace, Mods::default(), false, false));
    rt.frame(0.0);

    // FocusLost while Capturing (both enabled and after becoming disabled) fires on_cancel once.
    rt.state.events.clear();
    click(&mut rt);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["begin", "cancel"]);

    rt.state.events.clear();
    click(&mut rt);
    rt.state.disabled = true;
    rt.invalidate();
    rt.frame(0.0);
    // Runtime's blur-on-disable or explicit FocusLost cancels exactly once.
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert!(!rt.state.rec.is_recording());
    assert_eq!(rt.state.events, ["begin", "cancel"]);

    // Clicking while disabled does not fire on_begin.
    click(&mut rt);
    assert_eq!(rt.state.events, ["begin", "cancel"]);
}

#[test]
fn validate_and_change_compose_with_short_circuit_and_optional_lens_safety() {
    #[derive(Default)]
    struct App {
        slot: Option<ShortcutRecorderState>,
        policy_reject: bool,
        os_conflict: bool,
        drop_slot_in_validate: bool,
        clear_validate: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let lens: OptionalLens<ShortcutRecorderState> =
            Rc::new(pin_opt_lens(|s| s.cast::<App>().and_then(|a| a.slot.as_mut())));
        let validate: crate::ShortcutValidateHandler = Rc::new(|s, sc, _| {
            let a = s.downcast::<App>();
            a.log.push("validate");
            if a.drop_slot_in_validate {
                a.slot = None;
                return Ok(());
            }
            if a.policy_reject {
                let name = sc.map(ToString::to_string).unwrap_or_default();
                return Err(ShortcutRejection::Message(format!("{name} is reserved")));
            }
            Ok(())
        });
        let change: ShortcutChangeHandler = Rc::new(|s, _, _| {
            let a = s.downcast::<App>();
            a.log.push("change");
            if a.os_conflict { Err(ShortcutError::Conflict) } else { Ok(()) }
        });
        let on_begin = TxHandler::try_new(|a: &mut App, _| a.log.push("begin"));
        let on_cancel = TxHandler::try_new(|a: &mut App, _| a.log.push("cancel"));
        let idle = ShortcutRecorderState::new(None);
        let snap = s.slot.as_ref().unwrap_or(&idle);
        let mut builder = ErasedShortcutRecorder::with_optional_lens("rec", snap, el().size(200.0, 32.0), lens)
            .on_begin_handler(on_begin)
            .on_cancel_handler(on_cancel)
            .on_validate_handler(validate)
            .on_change_handler(change);
        if s.clear_validate {
            builder = builder.on_validate_handler_opt(None);
        }
        builder.build()
    }

    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let mut rt = Runtime::new(App::default(), view, (240.0, 80.0), Env { system_dark: false, scale: 1.0 });
    rt.frame(0.0);
    let (x, y) = rt.find("rec").unwrap();

    // Absent slot: none of begin / cancel / validate / change fire.
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert!(rt.state.log.is_empty());

    // Populate slot: policy rejection short-circuits on_change and sets custom Message.
    rt.state.slot = Some(ShortcutRecorderState::new(None));
    rt.state.policy_reject = true;
    rt.frame(0.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.physical_input(key_input(Code::KeyQ, ctrl, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["begin", "validate"]);
    let st = rt.state.slot.as_ref().unwrap();
    assert_eq!(
        st.rejection().map(|r| crate::shortcut_rejection_message(r, st.refused())).as_deref(),
        Some("ctrl+q is reserved")
    );
    assert!(st.error().is_none());

    // Policy allows -> on_change runs and Conflict surfaces in both error() and rejection().
    rt.state.policy_reject = false;
    rt.state.os_conflict = true;
    rt.frame(0.0);
    rt.physical_input(key_input(Code::KeyJ, ctrl, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["begin", "validate", "validate", "change"]);
    let st = rt.state.slot.as_ref().unwrap();
    assert_eq!(st.error(), Some(&ShortcutError::Conflict));
    assert_eq!(st.rejection(), Some(&ShortcutRejection::Error(ShortcutError::Conflict)));

    // Both allow -> commits chord without firing on_cancel.
    rt.state.os_conflict = false;
    rt.frame(0.0);
    rt.physical_input(key_input(Code::KeyM, ctrl, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["begin", "validate", "validate", "change", "validate", "change"]);
    assert_eq!(rt.state.slot.as_ref().unwrap().shortcut().unwrap().to_string(), "ctrl+m");
    assert!(!rt.state.slot.as_ref().unwrap().is_recording());

    // Clearing validate via on_validate_handler_opt(None) leaves on_change intact.
    rt.state.log.clear();
    rt.state.clear_validate = true;
    rt.frame(0.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.physical_input(key_input(Code::KeyN, ctrl, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["begin", "change"]);
    assert_eq!(rt.state.slot.as_ref().unwrap().shortcut().unwrap().to_string(), "ctrl+n");

    // Dropping the optional slot inside on_validate does not panic on post-validate finish.
    rt.state.log.clear();
    rt.state.clear_validate = false;
    rt.state.drop_slot_in_validate = true;
    rt.frame(0.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.physical_input(key_input(Code::KeyP, ctrl, true, false));
    rt.frame(0.0);
    assert!(rt.state.slot.is_none());
    assert_eq!(rt.state.log, ["begin", "validate", "change"]);
}

#[test]
fn commit_without_validate_or_change_does_not_fire_on_cancel() {
    #[derive(Default)]
    struct App {
        rec: ShortcutRecorderState,
        events: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        ShortcutRecorder::new("rec", &s.rec, el().size(200.0, 32.0), |s: &mut App| &mut s.rec)
            .on_begin(|s, _| s.events.push("begin"))
            .on_cancel(|s, _| s.events.push("cancel"))
            .build()
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 80.0), Env { system_dark: false, scale: 1.0 });
    rt.frame(0.0);
    let (x, y) = rt.find("rec").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.physical_input(key_input(Code::KeyB, Mods { ctrl: true, ..Mods::default() }, true, false));
    rt.frame(0.0);
    assert_eq!(rt.state.rec.shortcut().unwrap().to_string(), "ctrl+b");
    assert!(!rt.state.rec.is_recording());
    assert_eq!(rt.state.events, ["begin"]);
}

#[test]
fn meta_and_hyper_keys_wait_as_modifiers_during_capture() {
    let mut st = ShortcutRecorderState::new(None);
    st.begin();

    for key in [Code::Meta, Code::Hyper] {
        assert_eq!(
            st.step_physical(&key_input(key, Mods::default(), true, false), false, false),
            ShortcutStep::Consumed,
            "{key:?} must be treated as a held modifier during capture",
        );
        assert!(st.is_recording(), "{key:?} must keep capture active");
        assert!(st.error().is_none(), "{key:?} must not set an error");
        assert!(st.refused().is_none(), "{key:?} must not set a refused chord");
    }

    let mods = Mods { ctrl: true, ..Mods::default() };
    let step = st.step_physical(&key_input(Code::KeyK, mods, true, false), false, false);
    assert!(matches!(step, ShortcutStep::Propose(Some(_))));

    let plain_a: Shortcut = "a".parse().unwrap();
    let inv = ShortcutError::InvalidAccelerator("needs modifier".into());
    assert_eq!(shortcut_error_message_for_platform(&inv, Some(&plain_a), true), "Add ⌘, ⌃ or ⌥.");
    assert_eq!(shortcut_error_message_for_platform(&inv, Some(&plain_a), false), "Add Ctrl, Alt or Super.");
    let ctrl_k: Shortcut = "ctrl+k".parse().unwrap();
    assert_eq!(
        shortcut_error_message_for_platform(&ShortcutError::Conflict, Some(&ctrl_k), true),
        format!("{} is already in use.", ctrl_k.keycaps().join("")),
    );
    assert_eq!(
        shortcut_error_message_for_platform(&ShortcutError::Conflict, Some(&ctrl_k), false),
        format!("{} is already in use.", ctrl_k.keycaps().join("+")),
    );
}