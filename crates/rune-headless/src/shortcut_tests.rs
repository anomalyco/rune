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

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &serde_json::Value, state: &str) -> bool {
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
    assert_eq!(size_of::<El>(), 192);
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