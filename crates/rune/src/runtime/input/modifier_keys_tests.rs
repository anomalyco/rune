use super::*;
use crate::{Cx, El, Env, KeySide, TextEdit, TextStyle, col, el, text_input};

#[derive(Default)]
struct Keys { edit: TextEdit, app: Vec<KeyEvent>, field: Vec<KeyEvent>, field_takes: bool, chords: usize,
    recording: bool, recorded: Vec<PhysicalInput>, focus_lost: usize }
fn view(s: &Keys, _: &mut Cx<Keys>) -> El {
    col().size(300.0, 200.0)
        .child(text_input(&s.edit, TextStyle::new(14.0, 400.0)).single_line().key("field").size(200.0, 32.0)
            .on_edit(|s: &mut Keys| &mut s.edit)
            .on_input_key(|s: &mut Keys, ev, _| {
                if !matches!(ev.key, Key::Modifier { .. }) { return false; }
                s.field.push(ev.clone());
                s.field_takes
            }))
        .child(el().key("blank").size(100.0, 40.0))
        // A shortcut recorder: it takes every key while recording.
        .child(el().key("recorder").size(100.0, 40.0).focusable(true)
            .on_physical_input(|s: &mut Keys, ev, _| {
                if matches!(ev, PhysicalInput::FocusLost) { s.focus_lost += 1; }
                if s.recording { s.recorded.push(ev.clone()); }
                s.recording
            }))
}
fn runtime(enabled: bool) -> Runtime<Keys> {
    let mut rt = Runtime::new(Keys::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_modifier_keys(enabled);
    rt.on_key = Some(|s, ev, _| {
        // A typical chord binding: Cmd with any key.
        if ev.mods.cmd && matches!(ev.key, Key::Text(_) | Key::Command(_)) { s.chords += 1; }
        s.app.push(ev.clone());
        true
    });
    rt.frame(0.0);
    rt
}
fn click(rt: &mut Runtime<Keys>, key: &str) {
    let (x, y) = rt.find(key).unwrap(); rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
}
/// A physical modifier key, as hosts send it: `mods` from before the change, like macOS.
fn modifier(rt: &mut Runtime<Keys>, code: Code, pressed: bool, mods: Mods) -> bool {
    let redraw = rt.physical_with_fallback(PhysicalInput::Key { key: code, mods, pressed, repeat: false, text: None, consumed_mods: Default::default() }, None);
    rt.frame(0.0);
    redraw
}
fn flags(rt: &mut Runtime<Keys>, mods: Mods) -> bool {
    let redraw = rt.physical_with_fallback(PhysicalInput::Modifiers(mods), None);
    rt.frame(0.0);
    redraw
}
fn modifiers(log: &[KeyEvent]) -> Vec<(Modifier, bool)> {
    log.iter().filter_map(|ev| match ev.key { Key::Modifier { modifier, pressed } => Some((modifier, pressed)), _ => None }).collect()
}
const SHIFT: Mods = Mods { shift: true, ctrl: false, alt: false, logo: false, cmd: false };
const ALT: Mods = Mods { shift: false, ctrl: false, alt: true, logo: false, cmd: false };

#[test]
fn shift_alone_sends_press_and_release_with_side_and_mods_after_the_change() {
    let mut rt = runtime(true);
    assert!(modifier(&mut rt, Code::ShiftLeft, true, Mods::default()), "a press needs a frame");
    assert!(!flags(&mut rt, SHIFT), "the flags of a press already sent add nothing");
    assert!(modifier(&mut rt, Code::ShiftLeft, false, SHIFT));
    assert!(!flags(&mut rt, Mods::default()));
    assert_eq!(modifiers(&rt.state.app), [(Modifier::ShiftLeft, true), (Modifier::ShiftLeft, false)]);
    assert_eq!((rt.state.app[0].mods, rt.state.app[1].mods), (SHIFT, Mods::default()));
    assert_eq!(Modifier::ShiftLeft.side(), Some(KeySide::Left));
    assert!(!rt.kbd.focus.keyboard(), "a modifier tap shows no focus ring");
}

#[test]
fn right_option_is_told_apart_from_left_option() {
    let mut rt = runtime(true);
    modifier(&mut rt, Code::AltRight, true, Mods::default());
    modifier(&mut rt, Code::AltLeft, true, ALT);
    modifier(&mut rt, Code::AltRight, false, ALT);
    modifier(&mut rt, Code::AltLeft, false, ALT);
    assert_eq!(modifiers(&rt.state.app), [(Modifier::AltRight, true), (Modifier::AltLeft, true),
        (Modifier::AltRight, false), (Modifier::AltLeft, false)]);
    let alt: Vec<bool> = rt.state.app.iter().map(|ev| ev.mods.alt).collect();
    assert_eq!(alt, [true, true, true, false], "Option stays on while the other side is down");
    assert_eq!((Modifier::AltRight.side(), Modifier::Fn.side()), (Some(KeySide::Right), None));
}

#[test]
fn a_held_modifier_then_a_letter_is_the_usual_chord() {
    let mut rt = runtime(true);
    let cmd = Mods { cmd: true, ..Mods::default() };
    let code = if cfg!(target_os = "macos") { Code::SuperLeft } else { Code::ControlLeft };
    modifier(&mut rt, code, true, Mods::default());
    assert!(rt.state.app[0].mods.cmd);
    assert_eq!(rt.state.chords, 0, "the modifier alone is no chord");
    rt.physical_with_fallback(PhysicalInput::Key { key: Code::KeyK, mods: cmd, pressed: true, repeat: false, text: None, consumed_mods: Default::default() },
        Some(KeyEvent { key: Key::Command('k'), mods: cmd }));
    rt.frame(0.0);
    assert_eq!(rt.state.app[1], KeyEvent { key: Key::Command('k'), mods: cmd });
    assert_eq!(rt.state.chords, 1);
    // Shift held types capitals in a field as before.
    click(&mut rt, "field");
    modifier(&mut rt, Code::ShiftRight, true, Mods::default());
    rt.physical_with_fallback(PhysicalInput::Key { key: Code::KeyA, mods: SHIFT, pressed: true, repeat: false, text: None, consumed_mods: Default::default() },
        Some(KeyEvent { key: Key::Text("A".into()), mods: SHIFT }));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "A");
}

#[test]
fn modifier_keys_never_fire_chords_insert_text_or_repeat() {
    let mut rt = runtime(true);
    click(&mut rt, "field");
    rt.state.app.clear();
    for code in [Code::SuperLeft, Code::ControlLeft, Code::AltLeft, Code::ShiftLeft, Code::Fn] {
        modifier(&mut rt, code, true, Mods::default());
        rt.physical_with_fallback(PhysicalInput::Key { key: code, mods: Mods::default(), pressed: true, repeat: true, text: None, consumed_mods: Default::default() }, None);
        rt.frame(0.0);
        modifier(&mut rt, code, false, Mods::default());
    }
    assert_eq!(rt.state.chords, 0);
    assert_eq!(rt.state.edit.text, "");
    assert_eq!(rt.state.app.len(), 10, "one press and one release each, no repeats");
    assert!(rt.state.app.iter().all(|ev| matches!(ev.key, Key::Modifier { .. })));
    // A KeyEvent sent straight to a field's editor changes nothing either.
    let ev = KeyEvent { key: Key::Modifier { modifier: Modifier::ShiftLeft, pressed: true }, mods: SHIFT };
    assert_eq!(rt.state.edit.key(&ev, None), crate::edit::EditOutcome::default());
}

#[test]
fn a_focused_field_hears_modifiers_before_the_window_unless_nothing_is_focused() {
    let mut rt = runtime(true);
    modifier(&mut rt, Code::ShiftLeft, true, Mods::default());
    assert_eq!((rt.state.app.len(), rt.state.field.len()), (1, 0), "nothing focused: the window's on_key");
    modifier(&mut rt, Code::ShiftLeft, false, SHIFT);
    click(&mut rt, "field");
    rt.state.app.clear();
    rt.state.field_takes = true;
    modifier(&mut rt, Code::ControlRight, true, Mods::default());
    assert_eq!((rt.state.app.len(), rt.state.field.len()), (0, 1), "the field took it");
    rt.state.field_takes = false;
    modifier(&mut rt, Code::ControlRight, false, Mods { ctrl: true, ..Mods::default() });
    assert_eq!((rt.state.app.len(), rt.state.field.len()), (1, 2), "the field passed it on");
    assert_eq!(rt.state.app[0].key, Key::Modifier { modifier: Modifier::ControlRight, pressed: false });
}

#[test]
fn off_by_default_existing_handlers_see_no_modifier_keys() {
    let mut rt = runtime(false);
    assert!(!rt.modifier_keys());
    modifier(&mut rt, Code::ShiftLeft, true, Mods::default());
    assert!(!modifier(&mut rt, Code::ShiftLeft, false, SHIFT), "an unused release needs no frame");
    assert!(!flags(&mut rt, Mods::default()));
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert!(rt.state.app.is_empty());
}

#[test]
fn a_key_up_the_platform_never_sent_comes_from_the_flags_or_focus_loss() {
    let mut rt = runtime(true);
    let both = Mods { shift: true, alt: true, ..Mods::default() };
    modifier(&mut rt, Code::ShiftLeft, true, Mods::default());
    flags(&mut rt, SHIFT);
    modifier(&mut rt, Code::AltRight, true, SHIFT);
    flags(&mut rt, both);
    modifier(&mut rt, Code::Fn, true, both);
    assert!(flags(&mut rt, ALT), "Shift went off without its key-up");
    assert_eq!(modifiers(&rt.state.app)[3..], [(Modifier::ShiftLeft, false)]);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert_eq!(modifiers(&rt.state.app)[4..], [(Modifier::AltRight, false), (Modifier::Fn, false)]);
    assert!(rt.state.app[4..].iter().all(|ev| ev.mods == Mods::default()));
    assert!(!modifier(&mut rt, Code::AltRight, false, Mods::default()), "a late key-up is not sent twice");
    assert_eq!(rt.state.app.len(), 6);
}

#[test]
fn altgr_held_without_the_alt_flag_stays_down_until_its_key_up() {
    // X11 and Wayland report AltGr (Right Alt on many layouts) as Level 3, not `alt`.
    let mut rt = runtime(true);
    modifier(&mut rt, Code::AltRight, true, Mods::default());
    flags(&mut rt, Mods::default());
    flags(&mut rt, SHIFT);
    assert_eq!(modifiers(&rt.state.app), [(Modifier::AltRight, true)]);
    modifier(&mut rt, Code::AltRight, false, SHIFT);
    assert_eq!(modifiers(&rt.state.app), [(Modifier::AltRight, true), (Modifier::AltRight, false)]);
}

#[test]
fn a_recorder_takes_modifiers_first_and_on_key_never_hears_half_of_what_it_took() {
    let mut rt = runtime(true);
    click(&mut rt, "recorder");
    rt.state.recording = true;
    // Recording ⌥K: the recorder takes every key, and on_key hears none of it.
    modifier(&mut rt, Code::AltLeft, true, Mods::default());
    flags(&mut rt, ALT);
    rt.physical_with_fallback(PhysicalInput::Key { key: Code::KeyK, mods: ALT, pressed: true, repeat: false, text: None, consumed_mods: Default::default() },
        Some(KeyEvent { key: Key::Text("k".into()), mods: ALT }));
    rt.frame(0.0);
    rt.state.recording = false;
    assert!(!flags(&mut rt, Mods::default()), "Option's flag off is no release: its press was taken");
    assert!(!modifier(&mut rt, Code::AltLeft, false, ALT), "nor is its key-up");
    assert_eq!(rt.state.recorded.len(), 3);
    assert!(rt.state.app.is_empty());
    // A release the recorder takes ends the key silently, so the next press is heard.
    modifier(&mut rt, Code::ShiftLeft, true, Mods::default());
    rt.state.recording = true;
    modifier(&mut rt, Code::ShiftLeft, false, SHIFT);
    modifier(&mut rt, Code::AltRight, true, Mods::default());
    rt.state.recording = false;
    modifier(&mut rt, Code::ShiftLeft, true, Mods::default());
    assert_eq!(modifiers(&rt.state.app), [(Modifier::ShiftLeft, true), (Modifier::ShiftLeft, true)]);
    // A focus loss the recorder takes ends held keys silently, releases included.
    rt.state.recording = true;
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    rt.state.recording = false;
    assert!(matches!(rt.state.recorded.last(), Some(PhysicalInput::FocusLost)));
    assert_eq!(rt.state.app.len(), 2);
    assert!(!modifier(&mut rt, Code::ShiftLeft, false, SHIFT), "Shift was already ended");
    modifier(&mut rt, Code::AltRight, true, Mods::default());
    assert_eq!(modifiers(&rt.state.app)[2..], [(Modifier::AltRight, true)], "a key the recorder took is heard next time");
}

#[test]
fn a_blur_or_a_hide_releases_held_keys_once() {
    let mut rt = runtime(true);
    click(&mut rt, "recorder");
    rt.window_focus(true);
    modifier(&mut rt, Code::ShiftLeft, true, Mods::default());
    // How `--desktop` and headless scripts blur a window.
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(modifiers(&rt.state.app), [(Modifier::ShiftLeft, true), (Modifier::ShiftLeft, false)]);
    assert_eq!(rt.state.focus_lost, 1, "the recorder hears the blur too");
    // A hide, then the blur it may or may not bring.
    rt.window_focus(true);
    modifier(&mut rt, Code::AltRight, true, Mods::default());
    rt.keys_lost();
    assert!(rt.keys_queued(), "a hidden host steps a frame to deliver it");
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(modifiers(&rt.state.app)[2..], [(Modifier::AltRight, true), (Modifier::AltRight, false)]);
    assert_eq!(rt.state.focus_lost, 2);
    rt.window_focus(true);
    rt.keys_lost();
    rt.frame(0.0);
    assert_eq!(rt.state.focus_lost, 3, "a hide without a blur, after focus came back");
}

#[test]
fn a_focus_move_inside_the_window_keeps_modifiers_held() {
    let mut rt = runtime(true);
    modifier(&mut rt, Code::ShiftLeft, true, Mods::default());
    click(&mut rt, "recorder");
    click(&mut rt, "field");
    modifier(&mut rt, Code::ShiftLeft, false, SHIFT);
    assert_eq!(modifiers(&rt.state.app), [(Modifier::ShiftLeft, true), (Modifier::ShiftLeft, false)]);
}

#[test]
fn windows_altgr_clearing_control_and_alt_is_no_release() {
    let key = |key, pressed, mods| PhysicalInput::Key { key, mods, pressed, repeat: false, text: None, consumed_mods: Default::default() };
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let sent = |out: Vec<KeyEvent>| modifiers(&out);
    for altgr_clears in [true, false] {
        let mut keys = ModifierKeys { enabled: true, ..ModifierKeys::default() };
        keys.apply(&key(Code::ControlLeft, true, Mods::default()), None, false, altgr_clears);
        keys.apply(&PhysicalInput::Modifiers(ctrl), None, false, altgr_clears);
        keys.apply(&key(Code::AltRight, true, ctrl), None, false, altgr_clears);
        // Windows clears both flags while AltGr is down; X11 and Wayland leave Control on.
        let cleared = sent(keys.apply(&PhysicalInput::Modifiers(Mods::default()), None, false, altgr_clears));
        if !altgr_clears {
            assert_eq!(cleared, [(Modifier::ControlLeft, false)], "elsewhere a flag off is a key-up");
            continue;
        }
        assert!(cleared.is_empty(), "Left Control is still down");
        assert_eq!(sent(keys.apply(&key(Code::AltRight, false, Mods::default()), None, false, true)), [(Modifier::AltRight, false)]);
        assert!(sent(keys.apply(&PhysicalInput::Modifiers(ctrl), None, false, true)).is_empty());
        assert_eq!(sent(keys.apply(&key(Code::ControlLeft, false, ctrl), None, false, true)), [(Modifier::ControlLeft, false)]);
    }
}

#[test]
fn ctrl_shift_direction_chord_requires_windows_rtl_layout_and_disarms_on_other_keys_or_blur() {
    let ctrl = Mods { ctrl: true, cmd: !cfg!(target_os = "macos"), ..Mods::default() };
    let ctrl_shift = Mods { shift: true, ..ctrl };
    let ctrl_alt = Mods { alt: true, ..ctrl };
    let ctrl_alt_shift = Mods { shift: true, ..ctrl_alt };

    // Without an RTL keyboard layout installed, Ctrl+Shift never forces direction or redraws.
    let mut rt = runtime(false);
    rt.kbd.modifier_keys.rtl_layout_override = Some(false);
    click(&mut rt, "field");
    modifier(&mut rt, Code::ControlLeft, true, Mods::default());
    modifier(&mut rt, Code::ShiftRight, true, ctrl);
    assert!(!modifier(&mut rt, Code::ShiftRight, false, ctrl_shift), "no RTL layout: no redraw on release");
    modifier(&mut rt, Code::ControlLeft, false, ctrl);
    assert_eq!(rt.state.edit.forced_dir(), None);

    // With an RTL keyboard layout installed: fires on Windows only, and clear_dir restores natural.
    rt.kbd.modifier_keys.rtl_layout_override = Some(true);
    modifier(&mut rt, Code::ControlLeft, true, Mods::default());
    modifier(&mut rt, Code::ShiftRight, true, ctrl);
    // Repeat on held Shift does not disarm the chord.
    rt.physical_with_fallback(PhysicalInput::Key { key: Code::ShiftRight, mods: ctrl_shift, pressed: true, repeat: true, text: None, consumed_mods: Default::default() }, None);
    rt.frame(0.0);
    let redraw = modifier(&mut rt, Code::ShiftRight, false, ctrl_shift);
    modifier(&mut rt, Code::ControlLeft, false, ctrl);
    if cfg!(target_os = "windows") {
        assert!(redraw);
        assert_eq!(rt.state.edit.forced_dir(), Some(crate::el::Flow::Rtl));
        // Ctrl+Left Shift forces LTR on Ctrl release too.
        modifier(&mut rt, Code::ControlLeft, true, Mods::default());
        modifier(&mut rt, Code::ShiftLeft, true, ctrl);
        modifier(&mut rt, Code::ControlLeft, false, ctrl_shift);
        modifier(&mut rt, Code::ShiftLeft, false, SHIFT);
        assert_eq!(rt.state.edit.forced_dir(), Some(crate::el::Flow::Ltr));
        // App can clear forced direction back to natural.
        rt.state.edit.clear_dir();
        assert_eq!(rt.state.edit.forced_dir(), None);
    } else {
        assert!(!redraw);
        assert_eq!(rt.state.edit.forced_dir(), None, "non-Windows platforms have no Ctrl+Shift direction chord");
    }

    // Alt held before or during Ctrl+Shift disarms it.
    modifier(&mut rt, Code::AltLeft, true, Mods::default());
    modifier(&mut rt, Code::ControlLeft, true, ALT);
    modifier(&mut rt, Code::ShiftRight, true, ctrl_alt);
    modifier(&mut rt, Code::ShiftRight, false, ctrl_alt_shift);
    modifier(&mut rt, Code::ControlLeft, false, ctrl_alt);
    modifier(&mut rt, Code::AltLeft, false, ALT);
    assert_eq!(rt.state.edit.forced_dir(), None, "Alt held before Ctrl+Shift must disarm");

    modifier(&mut rt, Code::ControlLeft, true, Mods::default());
    modifier(&mut rt, Code::AltLeft, true, ctrl);
    modifier(&mut rt, Code::ShiftRight, true, ctrl_alt);
    modifier(&mut rt, Code::ShiftRight, false, ctrl_alt_shift);
    modifier(&mut rt, Code::AltLeft, false, ctrl_alt);
    modifier(&mut rt, Code::ControlLeft, false, ctrl);
    assert_eq!(rt.state.edit.forced_dir(), None, "Alt pressed during Ctrl+Shift must disarm");

    // Any non-modifier key between press and release disarms it.
    modifier(&mut rt, Code::ControlLeft, true, Mods::default());
    modifier(&mut rt, Code::ShiftRight, true, ctrl);
    rt.physical_with_fallback(
        PhysicalInput::Key { key: Code::KeyP, mods: ctrl_shift, pressed: true, repeat: false, text: None, consumed_mods: Default::default() },
        Some(KeyEvent { key: Key::Command('p'), mods: ctrl_shift }),
    );
    rt.frame(0.0);
    modifier(&mut rt, Code::ShiftRight, false, ctrl_shift);
    modifier(&mut rt, Code::ControlLeft, false, ctrl);
    assert_eq!(rt.state.edit.forced_dir(), None, "Ctrl+Shift+P must disarm");

    // FocusLost disarms a pending chord.
    modifier(&mut rt, Code::ControlLeft, true, Mods::default());
    modifier(&mut rt, Code::ShiftRight, true, ctrl);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    modifier(&mut rt, Code::ShiftRight, false, ctrl_shift);
    modifier(&mut rt, Code::ControlLeft, false, ctrl);
    assert_eq!(rt.state.edit.forced_dir(), None, "FocusLost must disarm a pending chord");

    // Moving focus to another element while armed disarms the chord.
    modifier(&mut rt, Code::ControlLeft, true, Mods::default());
    modifier(&mut rt, Code::ShiftRight, true, ctrl);
    click(&mut rt, "recorder");
    click(&mut rt, "field");
    modifier(&mut rt, Code::ShiftRight, false, ctrl_shift);
    modifier(&mut rt, Code::ControlLeft, false, ctrl);
    assert_eq!(rt.state.edit.forced_dir(), None, "focus move must disarm a pending chord");
}

#[test]
fn on_focus_lost_observes_without_ending_held_modifiers_silently() {
    #[derive(Default)]
    struct S { app: Vec<KeyEvent>, lost: usize, physical: usize }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(300.0, 200.0)
            .child(el().key("field").size(100.0, 40.0).focusable(true)
                .on_physical_input(|s: &mut S, ev, _| { if matches!(ev, PhysicalInput::FocusLost) { s.physical += 1; } false })
                .on_focus_lost(|s: &mut S, _| s.lost += 1))
            .child(crate::text(format!("lost {}", s.lost)).key("count"))
    }
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.on_key = Some(|s, ev, _| { s.app.push(ev.clone()); true });
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);
    rt.physical_with_fallback(PhysicalInput::Key { key: Code::AltLeft, mods: Mods::default(), pressed: true, repeat: false, text: None, consumed_mods: Default::default() }, None);
    rt.frame(0.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.lost, 1);
    assert_eq!(rt.state.physical, 1, "the physical handler still hears FocusLost");
    assert_eq!(modifiers(&rt.state.app), [(Modifier::AltLeft, true), (Modifier::AltLeft, false)]);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("lost 1")), "the view builds again");
}

#[test]
fn on_focus_lost_order_with_physical_and_focus_change_and_no_unused_cost() {
    #[derive(Default)]
    struct S { log: Vec<&'static str>, take_physical: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let take = s.take_physical;
        col().size(300.0, 200.0)
            .child(
                el().key("a").size(100.0, 40.0).focusable(true)
                    .on_physical_input(move |s: &mut S, ev, _| {
                        if matches!(ev, PhysicalInput::FocusLost) {
                            s.log.push("physical");
                            return take;
                        }
                        false
                    })
                    .on_focus_lost(|s: &mut S, _| s.log.push("focus_lost"))
                    .on_focus_change(|s: &mut S, focused, _| {
                        s.log.push(if focused { "focus_in" } else { "focus_out" });
                    }),
            )
            .child(el().key("b").size(100.0, 40.0).focusable(true))
    }
    let mut rt = Runtime::new(S { log: Vec::new(), take_physical: true }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Unused FocusSpec::EMPTY keeps focus_lost None without allocating.
    assert!(<crate::el::FocusSpec as crate::cold::Empty>::EMPTY.focus_lost.is_none());

    rt.update(|_, tx| tx.focus("a", false));
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["focus_in"]);
    rt.state.log.clear();

    // Window deactivation: physical -> focus_lost (even when physical returned true); no focus_change.
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["physical", "focus_lost"]);
    rt.state.log.clear();

    // Window returns: no blur; focus is still on "a".
    rt.window_focus(true);
    rt.frame(0.0);
    assert!(rt.state.log.is_empty());

    // Moving focus inside the window: physical -> focus_lost -> focus_out.
    rt.update(|_, tx| tx.focus("b", false));
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["physical", "focus_lost", "focus_out"]);
}

#[test]
fn inferred_modifier_releases_are_marked_on_tx_across_all_handlers() {
    assert!(!Tx::default().key_inferred(), "default Tx is not inferred");

    #[derive(Default)]
    struct Tap {
        edit: TextEdit,
        app: Vec<(Key, bool, Option<Code>)>,
        field: Vec<(Key, bool, Option<Code>)>,
        up: Vec<(Key, bool, Option<Code>)>,
        app_takes: bool,
        alt_armed: bool,
        alt_taps: usize,
    }
    fn view(s: &Tap, _: &mut Cx<Tap>) -> El {
        col().size(300.0, 200.0)
            .on_key_up(|s: &mut Tap, ev, tx| {
                s.up.push((ev.key.clone(), tx.key_inferred(), tx.physical_key()));
                true
            })
            .child(text_input(&s.edit, TextStyle::new(14.0, 400.0)).single_line().key("field").size(200.0, 32.0)
                .on_edit(|s: &mut Tap| &mut s.edit)
                .on_input_key(|s: &mut Tap, ev, tx| {
                    if !matches!(ev.key, Key::Modifier { .. }) { return false; }
                    s.field.push((ev.key.clone(), tx.key_inferred(), tx.physical_key()));
                    false
                }))
    }
    let mut rt = Runtime::new(Tap { app_takes: true, ..Tap::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.on_key = Some(|s, ev, tx| {
        s.app.push((ev.key.clone(), tx.key_inferred(), tx.physical_key()));
        match ev.key {
            Key::Modifier { modifier: Modifier::AltLeft, pressed: true } => s.alt_armed = true,
            Key::Modifier { modifier: Modifier::AltLeft, pressed: false } => {
                if s.alt_armed && !tx.key_inferred() { s.alt_taps += 1; }
                s.alt_armed = false;
            }
            _ => s.alt_armed = false,
        }
        s.app_takes
    });
    rt.frame(0.0);

    let key = |code, pressed, mods| PhysicalInput::Key {
        key: code, mods, pressed, repeat: false, text: None, consumed_mods: Default::default(),
    };

    // 1. Real physical Alt tap: neither press nor release is inferred; counts as a tap.
    rt.physical_with_fallback(key(Code::AltLeft, true, Mods::default()), None);
    rt.frame(0.0);
    rt.physical_with_fallback(PhysicalInput::Modifiers(ALT), None);
    rt.frame(0.0);
    rt.physical_with_fallback(key(Code::AltLeft, false, ALT), None);
    rt.frame(0.0);
    rt.physical_with_fallback(PhysicalInput::Modifiers(Mods::default()), None);
    rt.frame(0.0);
    assert_eq!(rt.state.alt_taps, 1);
    assert_eq!(rt.state.app, [
        (Key::Modifier { modifier: Modifier::AltLeft, pressed: true }, false, Some(Code::AltLeft)),
        (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, false, Some(Code::AltLeft)),
    ]);

    // 2. Wayland Alt+Tab leave: Modifiers(empty) then FocusLost synthesizes one inferred release,
    // which does NOT trigger a tap.
    rt.state.app.clear();
    rt.window_focus(true);
    rt.physical_with_fallback(key(Code::AltLeft, true, Mods::default()), None);
    rt.frame(0.0);
    rt.physical_with_fallback(PhysicalInput::Modifiers(ALT), None);
    rt.frame(0.0);
    rt.physical_with_fallback(PhysicalInput::Modifiers(Mods::default()), None);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.alt_taps, 1, "Alt+Tab leave must not trigger a lone Alt tap");
    assert_eq!(rt.state.app, [
        (Key::Modifier { modifier: Modifier::AltLeft, pressed: true }, false, Some(Code::AltLeft)),
        (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, true, None),
    ]);

    // 3. FocusLost / keys_lost release (including Fn, which has no Mods flag): inferred is true.
    rt.state.app.clear();
    rt.window_focus(true);
    rt.physical_with_fallback(key(Code::Fn, true, Mods::default()), None);
    rt.frame(0.0);
    rt.keys_lost();
    rt.frame(0.0);
    assert_eq!(rt.state.app, [
        (Key::Modifier { modifier: Modifier::Fn, pressed: true }, false, Some(Code::Fn)),
        (Key::Modifier { modifier: Modifier::Fn, pressed: false }, true, None),
    ]);

    // 4. Focused field (`on_input_key`) and unclaimed `on_key_up` both observe `key_inferred`.
    rt.window_focus(true);
    rt.update(|s, tx| {
        s.app.clear();
        s.field.clear();
        s.up.clear();
        s.app_takes = false;
        tx.focus("field", false);
    });
    rt.frame(0.0);
    rt.physical_with_fallback(key(Code::ShiftLeft, true, Mods::default()), None);
    rt.frame(0.0);
    rt.physical_with_fallback(PhysicalInput::Modifiers(SHIFT), None);
    rt.frame(0.0);
    rt.physical_with_fallback(PhysicalInput::Modifiers(Mods::default()), None);
    rt.frame(0.0);
    assert_eq!(rt.state.field, [
        (Key::Modifier { modifier: Modifier::ShiftLeft, pressed: true }, false, Some(Code::ShiftLeft)),
        (Key::Modifier { modifier: Modifier::ShiftLeft, pressed: false }, true, None),
    ]);
    assert_eq!(rt.state.up, [
        (Key::Modifier { modifier: Modifier::ShiftLeft, pressed: false }, true, None),
    ]);

    // 5. Direct `Runtime::key` and regular keys are never marked inferred.
    rt.state.app.clear();
    rt.state.app_takes = true;
    rt.key(KeyEvent { key: Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.app[0], (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, false, None));
    assert_eq!(rt.state.app.len(), 1, "focused field consumed the text key");
}

#[test]
fn leading_modifiers_before_same_frame_physical_release_stays_non_inferred() {
    #[derive(Default)]
    struct Log(Vec<(Modifier, bool, bool, Option<Code>)>);
    fn view(_: &Log, _: &mut Cx<Log>) -> El { el().size(100.0, 100.0) }
    let mut rt = Runtime::new(Log::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.on_key = Some(|s, ev, tx| {
        if let Key::Modifier { modifier, pressed } = ev.key {
            s.0.push((modifier, pressed, tx.key_inferred(), tx.physical_key()));
            return true;
        }
        false
    });
    rt.frame(0.0);

    let key = |code, pressed, mods| PhysicalInput::Key {
        key: code, mods, pressed, repeat: false, text: None, consumed_mods: Default::default(),
    };
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let ctrl_alt = Mods { ctrl: true, alt: true, ..Mods::default() };

    // Windows WM_SYSKEYDOWN / WM_SYSKEYUP order: ModifiersChanged arrives right before the
    // matching KeyboardInput in the same frame batch.
    rt.physical_with_fallback(PhysicalInput::Modifiers(ALT), None);
    rt.physical_with_fallback(key(Code::AltLeft, true, ALT), None);
    rt.frame(0.0);
    rt.state.0.clear();
    rt.physical_with_fallback(PhysicalInput::Modifiers(Mods::default()), None);
    rt.physical_with_fallback(key(Code::AltLeft, false, Mods::default()), None);
    rt.frame(0.0);
    assert_eq!(rt.state.0, [(Modifier::AltLeft, false, false, Some(Code::AltLeft))],
        "a real physical key-up right behind Modifiers(empty) stays non-inferred");

    // Mixed: Ctrl+Alt held, then Modifiers(empty) followed only by AltLeft's physical release ->
    // CtrlLeft is inferred-released while AltLeft is released by its physical key-up.
    rt.state.0.clear();
    rt.physical_with_fallback(PhysicalInput::Modifiers(ctrl), None);
    rt.physical_with_fallback(key(Code::ControlLeft, true, ctrl), None);
    rt.physical_with_fallback(PhysicalInput::Modifiers(ctrl_alt), None);
    rt.physical_with_fallback(key(Code::AltLeft, true, ctrl_alt), None);
    rt.frame(0.0);
    rt.state.0.clear();
    rt.physical_with_fallback(PhysicalInput::Modifiers(Mods::default()), None);
    rt.physical_with_fallback(key(Code::AltLeft, false, Mods::default()), None);
    rt.frame(0.0);
    assert_eq!(rt.state.0, [
        (Modifier::ControlLeft, false, true, None),
        (Modifier::AltLeft, false, false, Some(Code::AltLeft)),
    ]);

    // FocusLost barrier: a late key-up queued after FocusLost does not make the pre-blur
    // Modifiers(empty) release look physical.
    rt.state.0.clear();
    rt.window_focus(true);
    rt.physical_with_fallback(PhysicalInput::Modifiers(ALT), None);
    rt.physical_with_fallback(key(Code::AltLeft, true, ALT), None);
    rt.frame(0.0);
    rt.state.0.clear();
    rt.physical_with_fallback(PhysicalInput::Modifiers(Mods::default()), None);
    rt.window_focus(false);
    rt.physical_with_fallback(key(Code::AltLeft, false, Mods::default()), None);
    rt.frame(0.0);
    assert_eq!(rt.state.0, [(Modifier::AltLeft, false, true, None)]);
}

#[test]
fn alt_graph_emits_modifier_alt_graph_without_forcing_mods_alt() {
    use winit::keyboard::{Key as WKey, ModifiersState, NamedKey};

    #[derive(Default)]
    struct Log(Vec<(KeyEvent, bool, Option<Code>, crate::KeyModifierState)>);
    fn view(_: &Log, _: &mut Cx<Log>) -> El { el().size(100.0, 100.0) }
    let mut rt = Runtime::new(Log::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.on_key = Some(|s, ev, tx| {
        s.0.push((ev.clone(), tx.key_inferred(), tx.physical_key(), tx.key_modifier_state()));
        true
    });
    rt.frame(0.0);

    let send = |rt: &mut Runtime<Log>, physical: Code, logical_winit: WKey, mods: ModifiersState, pressed: bool| {
        let logical_mod = crate::input::host_events::logical_modifier_from_winit(&logical_winit, winit::keyboard::KeyLocation::Standard, None);
        let logical = pressed.then(|| crate::window::map_key(&logical_winit, mods)).flatten();
        let (core, mut app) = rt.split_mut();
        core.set_key_modifier_state(crate::input::host_events::map_key_modifier_state(mods));
        crate::input::host_events::keyboard_core_with_modifier(
            core,
            &mut app,
            crate::input::host_events::KeyInput {
                physical: Some(physical),
                logical,
                base: None,
                mods: crate::window::map_mods(mods),
                pressed,
                repeat: false,
                unhandled: None,
                text: None,
                consumed_mods: Mods::default(),
            },
            logical_mod,
        );
        rt.frame(0.0);
    };

    // Linux/Windows AltGr layout: physical AltRight mapped to NamedKey::AltGraph.
    send(&mut rt, Code::AltRight, WKey::Named(NamedKey::AltGraph), ModifiersState::ALT_GRAPH, true);
    send(&mut rt, Code::AltRight, WKey::Named(NamedKey::AltGraph), ModifiersState::empty(), false);
    assert_eq!(rt.state.0.len(), 2);
    assert_eq!(rt.state.0[0].0.key, Key::Modifier { modifier: Modifier::AltGraph, pressed: true });
    assert_eq!(rt.state.0[0].0.mods, Mods::default(), "AltGraph must never fabricate mods.alt = true");
    assert!(!rt.state.0[0].1);
    assert_eq!(rt.state.0[0].2, Some(Code::AltRight));
    assert!(rt.state.0[0].3.alt_graph());
    assert_eq!(rt.state.0[1].0.key, Key::Modifier { modifier: Modifier::AltGraph, pressed: false });
    assert_eq!(rt.state.0[1].0.mods, Mods::default());
    assert!(!rt.state.0[1].1);
    assert_eq!(rt.state.0[1].2, Some(Code::AltRight));
    assert!(!rt.state.0[1].3.alt_graph());
    assert_eq!(Modifier::AltGraph.side(), None);

    // Plain Right Alt layout: physical AltRight mapped to NamedKey::Alt still reports AltRight + mods.alt = true.
    rt.state.0.clear();
    send(&mut rt, Code::AltRight, WKey::Named(NamedKey::Alt), ModifiersState::empty(), true);
    send(&mut rt, Code::AltRight, WKey::Named(NamedKey::Alt), ModifiersState::ALT, false);
    assert_eq!(rt.state.0.len(), 2);
    assert_eq!(rt.state.0[0].0.key, Key::Modifier { modifier: Modifier::AltRight, pressed: true });
    assert!(rt.state.0[0].0.mods.alt);
    assert_eq!(rt.state.0[1].0.key, Key::Modifier { modifier: Modifier::AltRight, pressed: false });
    assert!(!rt.state.0[1].0.mods.alt);

    // Remapped key (e.g. lv3:caps_switch): physical CapsLock with logical AltGraph emits AltGraph, not Key::CapsLock.
    rt.state.0.clear();
    send(&mut rt, Code::CapsLock, WKey::Named(NamedKey::AltGraph), ModifiersState::ALT_GRAPH, true);
    rt.physical_with_fallback(PhysicalInput::FocusLost, None);
    rt.frame(0.0);
    assert_eq!(rt.state.0.len(), 2);
    assert_eq!(rt.state.0[0].0.key, Key::Modifier { modifier: Modifier::AltGraph, pressed: true });
    assert_eq!(rt.state.0[0].0.mods, Mods::default());
    assert_eq!(rt.state.0[1].0.key, Key::Modifier { modifier: Modifier::AltGraph, pressed: false });
    assert_eq!(rt.state.0[1].0.mods, Mods::default());
    assert!(rt.state.0[1].1, "focus loss infers AltGraph release");
    assert!(!rt.key_modifier_state().alt_graph(), "focus loss clears alt_graph");

    // Opt-in gating: with modifier_keys disabled, AltGraph emits no KeyEvent.
    rt.set_modifier_keys(false);
    rt.state.0.clear();
    send(&mut rt, Code::AltRight, WKey::Named(NamedKey::AltGraph), ModifiersState::ALT_GRAPH, true);
    send(&mut rt, Code::AltRight, WKey::Named(NamedKey::AltGraph), ModifiersState::empty(), false);
    assert!(rt.state.0.is_empty());
}

#[test]
fn windows_altgr_as_modifier_alt_graph_protects_held_control() {
    let key = |key, pressed, mods| PhysicalInput::Key { key, mods, pressed, repeat: false, text: None, consumed_mods: Default::default() };
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let mut keys = ModifierKeys { enabled: true, ..ModifierKeys::default() };
    keys.apply(&key(Code::ControlLeft, true, Mods::default()), None, false, true);
    keys.apply(&PhysicalInput::Modifiers(ctrl), None, false, true);
    let press = keys.apply(&key(Code::AltRight, true, ctrl), Some(Modifier::AltGraph), false, true);
    assert_eq!(modifiers(&press), [(Modifier::AltGraph, true)]);
    assert!(!press[0].mods.alt, "AltGraph must not set mods.alt");
    // Windows clears Control+Alt flags while AltGr is down: ControlLeft stays held.
    let cleared = modifiers(&keys.apply(&PhysicalInput::Modifiers(Mods::default()), None, false, true));
    assert!(cleared.is_empty());
    let rel = modifiers(&keys.apply(&key(Code::AltRight, false, Mods::default()), Some(Modifier::AltGraph), false, true));
    assert_eq!(rel, [(Modifier::AltGraph, false)]);
}

#[test]
fn lock_and_group_keys_reach_handlers_bypass_text_edit_and_match_chords() {
    use winit::keyboard::{Key as WKey, ModifiersState, NamedKey};

    let mut rt = runtime(false);
    click(&mut rt, "field");
    let cases = [
        (NamedKey::CapsLock, Code::CapsLock, Key::CapsLock, "capslock", "CapsLock"),
        (NamedKey::NumLock, Code::NumLock, Key::NumLock, "numlock", "NumLock"),
        (NamedKey::ModeChange, Code::Lang1, Key::ModeChange, "modechange", "ModeChange"),
        (NamedKey::GroupNext, Code::AltRight, Key::GroupNext, "groupnext", "GroupNext"),
    ];
    for (winit_named, code, expected_key, chord_name, dom_name) in cases {
        let mapped = crate::window::map_key(&WKey::Named(winit_named), ModifiersState::empty()).expect("named key mapped");
        assert_eq!(mapped.key, expected_key);
        assert_eq!(crate::dom_key(&expected_key).as_deref(), Some(dom_name));
        assert_eq!(crate::key_from_dom(dom_name), Some(expected_key.clone()));
        let chord = crate::Chord::parse(chord_name).expect("chord parses");
        assert!(chord.matches(&mapped), "chord {chord_name} matches");

        rt.state.app.clear();
        rt.physical_with_fallback(
            PhysicalInput::Key { key: code, mods: Mods::default(), pressed: true, repeat: false, text: None, consumed_mods: Default::default() },
            Some(mapped),
        );
        rt.frame(0.0);
        assert_eq!(rt.state.app.len(), 1, "{chord_name} reaches on_key even with modifier_keys off");
        assert_eq!(rt.state.app[0].key, expected_key);
    }
    assert!(rt.state.edit.text.is_empty(), "lock/group keys do not type into focused text fields");
}

#[test]
fn key_modifier_state_reports_locks_and_alt_graph_without_changing_mods() {
    use crate::KeyModifierState;
    use winit::keyboard::ModifiersState;

    // Verify Mods remains the 5-field literal-constructible struct.
    let literal = Mods { shift: false, cmd: false, alt: false, ctrl: false, logo: false };
    assert_eq!(literal, Mods::default());

    let empty = KeyModifierState::default();
    assert!(empty.is_empty());
    assert!(!empty.caps_lock() && !empty.num_lock() && !empty.scroll_lock() && !empty.alt_graph());

    let all = empty
        .with_caps_lock(true)
        .with_num_lock(true)
        .with_scroll_lock(true)
        .with_alt_graph(true);
    assert!(!all.is_empty());
    assert!(all.caps_lock() && all.num_lock() && all.scroll_lock() && all.alt_graph());
    assert!(!all.with_num_lock(false).num_lock());

    #[derive(Default)]
    struct Seen { mods: Vec<Mods>, ext: Vec<KeyModifierState> }
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El { el().size(100.0, 100.0) }
    let mut rt = Runtime::new(Seen::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        s.mods.push(ev.mods);
        s.ext.push(tx.key_modifier_state());
        true
    });
    rt.frame(0.0);

    let mut host_mods = ModifiersState::empty();
    let next = ModifiersState::CAPS_LOCK | ModifiersState::NUM_LOCK | ModifiersState::SCROLL_LOCK | ModifiersState::ALT_GRAPH;
    {
        let (core, mut app) = rt.split_mut();
        crate::input::host_events::modifiers(core, &mut app, &mut host_mods, next);
    }
    rt.frame(0.0);
    assert_eq!(rt.key_modifier_state(), all);

    // Typing a letter while CapsLock+NumLock+ScrollLock+AltGr are active keeps Mods::default().
    rt.key(KeyEvent { key: Key::Text("A".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.mods, [Mods::default()]);
    assert_eq!(rt.state.ext, [all]);

    // Web DOM flags helper maps all 5 extended bits into ModifiersState -> KeyModifierState.
    let web = crate::input::host_events::modifiers_from_web_flags(false, false, false, false, true, false, true, true, true);
    let web_ext = crate::input::host_events::map_key_modifier_state(web);
    assert!(web_ext.caps_lock() && !web_ext.num_lock() && web_ext.scroll_lock() && web_ext.alt_graph() && web_ext.hyper() && !web_ext.xkb_meta());
    assert_eq!(crate::window::map_mods(web), Mods::default());
}

#[test]
fn hyper_and_xkb_meta_emit_distinct_modifiers_and_state_without_setting_mods_logo() {
    use crate::KeyModifierState;
    use winit::keyboard::{Key as WKey, KeyLocation, ModifiersState, NamedKey};

    assert_eq!(Modifier::HyperLeft.side(), Some(KeySide::Left));
    assert_eq!(Modifier::HyperRight.side(), Some(KeySide::Right));
    assert_eq!(Modifier::MetaLeft.side(), Some(KeySide::Left));
    assert_eq!(Modifier::MetaRight.side(), Some(KeySide::Right));

    // ModifiersState::HYPER and XKB_META map into KeyModifierState without setting Mods::logo.
    let hyper_only = ModifiersState::HYPER;
    assert_eq!(crate::window::map_mods(hyper_only), Mods::default());
    let ext = crate::input::host_events::map_key_modifier_state(hyper_only);
    assert!(ext.hyper() && !ext.xkb_meta() && !ext.is_empty());

    let meta_only = ModifiersState::XKB_META;
    assert_eq!(crate::window::map_mods(meta_only), Mods::default());
    let ext = crate::input::host_events::map_key_modifier_state(meta_only);
    assert!(ext.xkb_meta() && !ext.hyper() && !ext.is_empty());

    #[derive(Default)]
    struct Log(Vec<(KeyEvent, bool, Option<Code>, KeyModifierState)>);
    fn view(_: &Log, _: &mut Cx<Log>) -> El { el().size(100.0, 100.0) }
    let mut rt = Runtime::new(Log::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.on_key = Some(|s, ev, tx| {
        s.0.push((ev.clone(), tx.key_inferred(), tx.physical_key(), tx.key_modifier_state()));
        true
    });
    rt.frame(0.0);

    let send = |rt: &mut Runtime<Log>,
                physical: Code,
                logical_winit: WKey,
                loc: KeyLocation,
                unmodified: Option<WKey>,
                mods: ModifiersState,
                pressed: bool| {
        let logical_mod = crate::input::host_events::logical_modifier_from_winit(&logical_winit, loc, unmodified.as_ref());
        let logical = pressed.then(|| crate::window::map_key(&logical_winit, mods)).flatten();
        let (core, mut app) = rt.split_mut();
        core.set_key_modifier_state(crate::input::host_events::map_key_modifier_state(mods));
        crate::input::host_events::keyboard_core_with_modifier(
            core,
            &mut app,
            crate::input::host_events::KeyInput {
                physical: Some(physical),
                logical,
                base: None,
                mods: crate::window::map_mods(mods),
                pressed,
                repeat: false,
                unhandled: None,
                text: None,
                consumed_mods: Mods::default(),
            },
            logical_mod,
        );
        rt.frame(0.0);
    };

    // 1. caps:hyper: physical CapsLock mapped to Hyper_L emits HyperLeft, never Key::CapsLock or mods.logo.
    send(&mut rt, Code::CapsLock, WKey::Named(NamedKey::Hyper), KeyLocation::Left, Some(WKey::Named(NamedKey::Hyper)), ModifiersState::HYPER, true);
    send(&mut rt, Code::CapsLock, WKey::Named(NamedKey::Hyper), KeyLocation::Left, Some(WKey::Named(NamedKey::Hyper)), ModifiersState::empty(), false);
    assert_eq!(rt.state.0.len(), 2);
    assert_eq!(rt.state.0[0].0.key, Key::Modifier { modifier: Modifier::HyperLeft, pressed: true });
    assert_eq!(rt.state.0[0].0.mods, Mods::default());
    assert!(rt.state.0[0].3.hyper() && !rt.state.0[0].3.xkb_meta());
    assert_eq!(rt.state.0[1].0.key, Key::Modifier { modifier: Modifier::HyperLeft, pressed: false });
    assert!(!rt.state.0[1].3.hyper());

    // 2. Right Hyper (Hyper_R) on physical SuperRight emits HyperRight without mods.logo.
    rt.state.0.clear();
    send(&mut rt, Code::SuperRight, WKey::Named(NamedKey::Hyper), KeyLocation::Right, Some(WKey::Named(NamedKey::Hyper)), ModifiersState::HYPER, true);
    send(&mut rt, Code::SuperRight, WKey::Named(NamedKey::Hyper), KeyLocation::Right, Some(WKey::Named(NamedKey::Hyper)), ModifiersState::empty(), false);
    assert_eq!(rt.state.0[0].0.key, Key::Modifier { modifier: Modifier::HyperRight, pressed: true });
    assert!(!rt.state.0[0].0.mods.logo);
    assert_eq!(rt.state.0[1].0.key, Key::Modifier { modifier: Modifier::HyperRight, pressed: false });

    // 3. altwin:meta_win: physical SuperLeft/SuperRight mapped to Meta_L/Meta_R emit MetaLeft/MetaRight without mods.logo.
    rt.state.0.clear();
    send(&mut rt, Code::SuperLeft, WKey::Named(NamedKey::Meta), KeyLocation::Left, Some(WKey::Named(NamedKey::Meta)), ModifiersState::XKB_META, true);
    send(&mut rt, Code::SuperRight, WKey::Named(NamedKey::Meta), KeyLocation::Right, Some(WKey::Named(NamedKey::Meta)), ModifiersState::XKB_META, true);
    rt.physical_with_fallback(PhysicalInput::FocusLost, None);
    rt.frame(0.0);
    assert_eq!(rt.state.0.len(), 4);
    assert_eq!(rt.state.0[0].0.key, Key::Modifier { modifier: Modifier::MetaLeft, pressed: true });
    assert!(!rt.state.0[0].0.mods.logo);
    assert!(rt.state.0[0].3.xkb_meta());
    assert_eq!(rt.state.0[1].0.key, Key::Modifier { modifier: Modifier::MetaRight, pressed: true });
    assert_eq!(rt.state.0[2].0.key, Key::Modifier { modifier: Modifier::MetaLeft, pressed: false });
    assert!(rt.state.0[2].1, "focus loss infers MetaLeft release");
    assert_eq!(rt.state.0[3].0.key, Key::Modifier { modifier: Modifier::MetaRight, pressed: false });
    assert!(rt.state.0[3].1, "focus loss infers MetaRight release");
    assert!(!rt.key_modifier_state().xkb_meta(), "focus loss clears xkb_meta");

    // 4. Shifted Alt_L on default US XKB ([ Alt_L, Meta_L ]) keeps AltLeft so Shift-first release never sticks.
    rt.state.0.clear();
    send(&mut rt, Code::AltLeft, WKey::Named(NamedKey::Meta), KeyLocation::Left, Some(WKey::Named(NamedKey::Alt)), ModifiersState::SHIFT | ModifiersState::ALT, true);
    send(&mut rt, Code::AltLeft, WKey::Named(NamedKey::Alt), KeyLocation::Left, Some(WKey::Named(NamedKey::Alt)), ModifiersState::empty(), false);
    assert_eq!(rt.state.0.len(), 2);
    assert_eq!(rt.state.0[0].0.key, Key::Modifier { modifier: Modifier::AltLeft, pressed: true });
    assert!(rt.state.0[0].0.mods.alt);
    assert_eq!(rt.state.0[1].0.key, Key::Modifier { modifier: Modifier::AltLeft, pressed: false });

    // 5. Hyper+k and Meta+k in a focused text field never insert text and reach on_key.
    let mut text_rt = runtime(false);
    click(&mut text_rt, "field");
    text_rt.set_key_modifier_state(KeyModifierState::default().with_hyper(true));
    text_rt.key(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
    text_rt.frame(0.0);
    text_rt.set_key_modifier_state(KeyModifierState::default().with_xkb_meta(true));
    text_rt.key(KeyEvent { key: Key::Text("m".into()), mods: Mods::default() });
    text_rt.frame(0.0);
    assert!(text_rt.state.edit.text.is_empty(), "Hyper/Meta chords must not insert text into focused inputs");
    assert_eq!(text_rt.state.app.len(), 2);
    assert_eq!(text_rt.state.app[0].key, Key::Text("k".into()));
    assert_eq!(text_rt.state.app[1].key, Key::Text("m".into()));
}

