use std::time::Duration;

use super::{KeyboardDispatch, should_redraw_after_polled_keys, step_immediate_core};
use crate::frame::clock::FrameClock;
use crate::input::host_events::{KeyInput, ime_core, keyboard_core};
use crate::runtime::Runtime;
use crate::{El, Env, Ime, Key, KeyEvent, Mods, PhysicalKeyCode, TextEdit, TextStyle, Tx, col, el, text_input};

fn step_rt<S: 'static>(
    policy: KeyboardDispatch,
    rt: &mut Runtime<S>,
    clock: &mut FrameClock,
    now: crate::time::Instant,
    compositing: bool,
) -> bool {
    let (core, mut app) = rt.split_mut();
    step_immediate_core(policy, core, &mut app, clock, now, compositing)
}

fn press_char_input(ch: char, code: PhysicalKeyCode) -> KeyInput {
    let s = ch.to_string();
    KeyInput {
        physical: Some(code),
        logical: Some(KeyEvent { key: Key::Text(s.clone()), mods: Mods::default() }),
        base: Some(ch),
        mods: Mods::default(),
        pressed: true,
        repeat: false,
        unhandled: None,
        text: Some(s),
        consumed_mods: Mods::default(),
    }
}

#[test]
fn keyboard_dispatch_defaults_to_batched() {
    assert_eq!(KeyboardDispatch::default(), KeyboardDispatch::Batched);
    assert!(!KeyboardDispatch::Batched.is_immediate());
    assert!(KeyboardDispatch::Immediate.is_immediate());
}

#[test]
fn batched_policy_leaves_queued_keys_for_next_frame() {
    let mut rt = Runtime::new(
        Vec::<Key>::new(),
        |_, _| el().size(200.0, 100.0),
        (200.0, 100.0),
        Env::default(),
    );
    rt.on_key = Some(|keys, ev, _| {
        keys.push(ev.key.clone());
        true
    });
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    let queued = {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, press_char_input('a', PhysicalKeyCode::KeyA))
    };
    assert!(queued);
    assert!(rt.has_input_waiting());
    assert!(!step_rt(KeyboardDispatch::Batched, &mut rt, &mut clock, t0 + Duration::from_millis(2), false));
    assert!(rt.state.is_empty(), "Batched policy must not drain before the next frame");
    assert!(rt.has_input_waiting(), "Batched policy keeps input queued for the next frame");

    clock.advance(&mut rt, t0 + Duration::from_millis(16), false);
    assert_eq!(rt.state, vec![Key::Text("a".into())]);
    assert!(!rt.has_input_waiting());
}

#[test]
fn immediate_policy_drains_press_repeat_and_release_without_double_delivery() {
    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
    }
    let view = |_: &S, _: &mut crate::Cx<S>| -> El {
        el().key("root")
            .size(200.0, 100.0)
            .focusable(true)
            .on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Text("x".into()) {
                    s.log.push("press");
                    return true;
                }
                false
            })
            .on_key_up(|s: &mut S, ev, _| {
                if ev.key == Key::Text("x".into()) {
                    s.log.push("release");
                    return true;
                }
                false
            })
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::default());
    rt.update(|_, tx| tx.focus("root", false));
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    // 1. Press drains immediately, not again on the next paced draw.
    let queued = {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, press_char_input('x', PhysicalKeyCode::KeyX))
    };
    assert!(queued);
    assert!(step_rt(KeyboardDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(2), false));
    assert_eq!(rt.state.log, vec!["press"]);
    assert!(!rt.has_input_waiting());

    clock.advance(&mut rt, t0 + Duration::from_millis(16), false);
    assert_eq!(rt.state.log, vec!["press"], "next paced frame must not redeliver the press");

    // 2. Repeat drains immediately without double delivery.
    let mut repeat = press_char_input('x', PhysicalKeyCode::KeyX);
    repeat.repeat = true;
    let queued = {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, repeat)
    };
    assert!(queued);
    assert!(step_rt(KeyboardDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(20), false));
    assert_eq!(rt.state.log, vec!["press", "press"]);
    clock.advance(&mut rt, t0 + Duration::from_millis(32), false);
    assert_eq!(rt.state.log, vec!["press", "press"]);

    // 3. Release drains immediately without double delivery.
    let release = KeyInput {
        physical: Some(PhysicalKeyCode::KeyX),
        logical: Some(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() }),
        base: Some('x'),
        mods: Mods::default(),
        pressed: false,
        repeat: false,
        unhandled: None,
        text: None,
        consumed_mods: Mods::default(),
    };
    let queued = {
        let (core, mut app) = rt.split_mut();
        keyboard_core(core, &mut app, release)
    };
    assert!(queued);
    assert!(step_rt(KeyboardDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(35), false));
    assert_eq!(rt.state.log, vec!["press", "press", "release"]);
    clock.advance(&mut rt, t0 + Duration::from_millis(48), false);
    assert_eq!(rt.state.log, vec!["press", "press", "release"]);
}

#[test]
fn immediate_dispatch_preserves_fifo_order_with_earlier_pointer_and_ime_events() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        events: Vec<String>,
    }
    let view = |s: &S, _: &mut crate::Cx<S>| -> El {
        col().size(300.0, 200.0).children([
            el().key("btn")
                .size(120.0, 40.0)
                .on_press(|s: &mut S, tx: &mut Tx| {
                    s.events.push("click".into());
                    tx.focus("field", false);
                }),
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .size(200.0, 40.0)
                .on_edit(|s: &mut S| &mut s.edit),
        ])
    };
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::default());
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    // Queue a pointer click that focuses the field, then an IME preedit, then an IME commit.
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    ime_core(rt.core_mut(), None, Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
    ime_core(rt.core_mut(), None, Ime::Commit("日".into()));

    assert!(step_rt(KeyboardDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(3), false));
    assert_eq!(rt.state.edit.text, "日", "click focused field before IME commit landed");
    assert_eq!(rt.state.events, vec!["click"], "click ran once before IME commit");
    assert!(!rt.has_input_waiting());

    // Subsequent paced frame must not replay the click or commit.
    clock.advance(&mut rt, t0 + Duration::from_millis(16), false);
    assert_eq!(rt.state.edit.text, "日");
    assert_eq!(rt.state.events, vec!["click"]);
}

#[test]
fn immediate_dispatch_drains_chained_send_key_and_caps_self_requeue() {
    // 1. Finite chain in a non-polling app drains immediately in the same step.
    #[derive(Default)]
    struct Chain {
        seen: Vec<Key>,
    }
    let mut rt = Runtime::new(Chain::default(), |_, _| el().size(100.0, 100.0), (100.0, 100.0), Env::default());
    rt.on_key = Some(|s, ev, tx| {
        s.seen.push(ev.key.clone());
        if ev.key == Key::Text("a".into()) {
            tx.send_key(KeyEvent { key: Key::Text("b".into()), mods: Mods::default() });
        }
        true
    });
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
    assert!(step_rt(KeyboardDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(2), false));
    assert_eq!(rt.state.seen, vec![Key::Text("a".into()), Key::Text("b".into())]);
    assert!(!rt.has_input_waiting());

    // 2. Self-requeueing key handler is bounded and schedules a continuation wake instead of spinning.
    let mut spin = Runtime::new(0usize, |_, _| el().size(100.0, 100.0), (100.0, 100.0), Env::default());
    spin.on_key = Some(|count, _, tx| {
        *count += 1;
        tx.send_key(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
        true
    });
    let mut spin_clock = FrameClock::new(t0);
    spin_clock.advance(&mut spin, t0, false);

    spin.key(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
    assert!(step_rt(KeyboardDispatch::Immediate, &mut spin, &mut spin_clock, t0 + Duration::from_millis(2), false));
    // Initial pass + 4 bounded follow-up rounds = 5 deliveries, then capped with a continuation wake.
    assert_eq!(spin.state, 5);
    assert!(spin.wake_deadline().is_some(), "capped drain must schedule a continuation wake");
}

#[test]
fn immediate_dispatch_surfaces_clipboard_shell_urgent_and_ime_focus_before_draw() {
    let view = |edit: &TextEdit, _: &mut crate::Cx<TextEdit>| -> El {
        text_input(edit, TextStyle::new(14.0, 400.0))
            .key("editor")
            .size(240.0, 40.0)
            .on_edit(|s: &mut TextEdit| s)
    };
    let mut rt = Runtime::new(TextEdit::new("hello"), view, (300.0, 100.0), Env::default());
    rt.on_key = Some(|_, ev, tx| {
        if ev.key == Key::Text("c".into()) {
            tx.copy("copied-now");
            tx.set_title("Updated Title");
            tx.request_urgent_frame();
            tx.focus("editor", false);
            return true;
        }
        false
    });
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    assert!(rt.ime_area.is_none());

    let memory = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&memory);

    rt.key(KeyEvent { key: Key::Text("c".into()), mods: Mods::default() });
    assert!(step_rt(KeyboardDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(1), false));
    clipboard.flush_core(rt.core_mut());
    assert_eq!(memory.text().as_deref().map(String::as_str), Some("copied-now"));
    assert_eq!(rt.core_mut().host.window_title.take_change(), Some("Updated Title"));
    assert!(rt.core_mut().take_urgent_frame());
    assert!(rt.ime_area.is_some(), "Tx::focus during immediate step updates IME cursor area before draw");
}

#[test]
fn polled_keys_gate_skips_immediate_dispatch_when_nothing_queued_and_handles_missing_loop() {
    // 1. Empty per-turn poll (redraw == false) must never invoke immediate dispatch, even when
    //    an event loop is present and unrelated pointer input is waiting in the runtime.
    let mut rt = Runtime::new(
        0usize,
        |_, _| el().size(100.0, 100.0).on_press(|clicks: &mut usize| *clicks += 1),
        (100.0, 100.0),
        Env::default(),
    );
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    rt.pointer_move(24.0, 24.0);
    rt.pointer_down(24.0, 24.0);
    rt.pointer_up(24.0, 24.0);
    assert!(rt.has_input_waiting());

    let mut calls = 0usize;
    let redraw = should_redraw_after_polled_keys(false, Some(()), |()| {
        calls += 1;
        step_rt(KeyboardDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(2), false)
    });
    assert!(!redraw);
    assert_eq!(calls, 0, "empty fn_key/media_keys poll must not call dispatch_immediate_keyboard");
    assert_eq!(rt.state, 0, "queued pointer click must not be drained by an empty key poll");
    assert!(rt.has_input_waiting(), "queued pointer input must remain untouched for normal pacing");

    // 2. Host::stop_showing passes event_loop = None: queued keys skip immediate dispatch and
    //    still request a redraw.
    let mut stop_calls = 0usize;
    assert!(should_redraw_after_polled_keys(true, Option::<()>::None, |()| {
        stop_calls += 1;
        true
    }));
    assert_eq!(stop_calls, 0);

    // 3. Queued keys with Some(event_loop): dispatched suppresses duplicate redraw; batched keeps it.
    let mut imm_calls = 0usize;
    assert!(!should_redraw_after_polled_keys(true, Some(()), |()| {
        imm_calls += 1;
        step_rt(KeyboardDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(3), false)
    }));
    assert_eq!(imm_calls, 1);
    assert_eq!(rt.state, 1);
    assert!(!rt.has_input_waiting());

    let mut batched_calls = 0usize;
    assert!(should_redraw_after_polled_keys(true, Some(()), |()| {
        batched_calls += 1;
        step_rt(KeyboardDispatch::Batched, &mut rt, &mut clock, t0 + Duration::from_millis(4), false)
    }));
    assert_eq!(batched_calls, 1);
}

#[test]
fn unidentified_key_press_disarms_lone_alt_tap_in_fifo_order() {
    use crate::Modifier;
    use crate::input::host_events::{keyboard_core_with_modifier, modifiers_core};

    let mut rt = Runtime::new(
        0usize,
        |_, _| {
            el().size(100.0, 100.0).on_menu_bar_key(|taps: &mut usize, ev, _| {
                if matches!(ev.key, Key::Modifier { modifier: Modifier::AltLeft, pressed: false }) {
                    *taps += 1;
                    return true;
                }
                false
            })
        },
        (100.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);

    let alt = Mods { alt: true, ..Mods::default() };
    let none = Mods::default();
    let send = |rt: &mut Runtime<usize>,
                physical: Option<PhysicalKeyCode>,
                mods: Mods,
                pressed: bool,
                logical_mod: Option<Modifier>| {
        let (core, mut app) = rt.split_mut();
        keyboard_core_with_modifier(
            core,
            &mut app,
            KeyInput {
                physical,
                logical: None,
                base: None,
                mods,
                pressed,
                repeat: false,
                unhandled: None,
                text: None,
                consumed_mods: Mods::default(),
            },
            logical_mod,
        )
    };
    let send_mods = |rt: &mut Runtime<usize>, mods: Mods| {
        let (core, mut app) = rt.split_mut();
        modifiers_core(core, &mut app, mods);
    };

    // 1. Across frames (e.g. push-to-talk holding Left Alt, then injecting 0xE8 down/up before
    //    replaying Left Alt up): mask press disarms without requesting a redraw and clears cues
    //    on release.
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    rt.frame(0.0);
    assert!(rt.keyboard_cues());
    assert!(!send(&mut rt, None, alt, true, None));
    assert!(!send(&mut rt, None, alt, false, None));
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    rt.frame(0.0);
    assert_eq!(rt.state, 0, "masked Alt release must not activate the menu bar");
    assert!(!rt.keyboard_cues());

    // 2. Same-frame batch with Windows WM_SYSKEYUP ModifiersChanged ordering.
    send_mods(&mut rt, alt);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    assert!(!send(&mut rt, None, alt, true, None));
    assert!(!send(&mut rt, None, alt, false, None));
    send_mods(&mut rt, none);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    rt.frame(0.0);
    assert_eq!(rt.state, 0, "same-batch masked Alt release must stay disarmed");

    // 3. An unidentified key release alone or an unidentified Alt modifier does not disarm.
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    rt.frame(0.0);
    assert!(!send(&mut rt, None, alt, false, None));
    assert!(!send(&mut rt, None, alt, true, Some(Modifier::AltLeft)));
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    rt.frame(0.0);
    assert_eq!(rt.state, 1, "release-only or Alt-tagged unidentified event must not disarm");

    // 4. An unidentified non-Alt logical modifier (such as AltGraph) does disarm.
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    rt.frame(0.0);
    assert!(!send(&mut rt, None, alt, true, Some(Modifier::AltGraph)));
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    rt.frame(0.0);
    assert_eq!(rt.state, 1);

    // 5. Strict FIFO ordering in one batch: tap 1 (before mask) fires, tap 2 (masked) does not,
    //    tap 3 (after masked tap) fires.
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    send(&mut rt, None, none, true, None);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    send(&mut rt, None, alt, true, None);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    rt.frame(0.0);
    assert_eq!(rt.state, 3);
}

#[test]
fn held_lone_alt_tap_at_rest_survives_leading_modifiers_changed() {
    use crate::Modifier;
    use crate::input::host_events::{keyboard_core_with_modifier, modifiers_core};

    let mut rt = Runtime::new(
        Vec::<Modifier>::new(),
        |_, _| {
            el().size(100.0, 100.0).on_menu_bar_key(|taps: &mut Vec<Modifier>, ev, _| {
                if let Key::Modifier { modifier, pressed: false } = ev.key {
                    taps.push(modifier);
                    return true;
                }
                false
            })
        },
        (100.0, 100.0),
        Env::default(),
    );
    assert!(!rt.modifier_keys(), "must work without App::modifier_keys(true)");
    rt.frame(0.0);

    let alt = Mods { alt: true, ..Mods::default() };
    let none = Mods::default();
    let send = |rt: &mut Runtime<Vec<Modifier>>,
                physical: Option<PhysicalKeyCode>,
                mods: Mods,
                pressed: bool,
                logical_mod: Option<Modifier>| {
        let (core, mut app) = rt.split_mut();
        keyboard_core_with_modifier(
            core,
            &mut app,
            KeyInput {
                physical,
                logical: None,
                base: None,
                mods,
                pressed,
                repeat: false,
                unhandled: None,
                text: None,
                consumed_mods: Mods::default(),
            },
            logical_mod,
        )
    };
    let send_mods = |rt: &mut Runtime<Vec<Modifier>>, mods: Mods| {
        let (core, mut app) = rt.split_mut();
        modifiers_core(core, &mut app, mods)
    };

    // 1. Windows WM_SYSKEYDOWN settled to rest, then WM_SYSKEYUP (ModifiersChanged(none) followed
    //    immediately by the physical Alt release) activates the menu bar for both AltLeft and
    //    plain AltRight without App::modifier_keys(true).
    for (code, expected) in [
        (PhysicalKeyCode::AltLeft, Modifier::AltLeft),
        (PhysicalKeyCode::AltRight, Modifier::AltRight),
    ] {
        send_mods(&mut rt, alt);
        send(&mut rt, Some(code), alt, true, None);
        rt.frame(0.0);
        assert!(rt.keyboard_cues());

        assert!(send_mods(&mut rt, none), "clearing armed Alt at rest must request a frame");
        assert!(rt.keyboard_cues(), "leading Modifiers(none) must wait for the trailing key-up");
        send(&mut rt, Some(code), none, false, None);
        rt.frame(0.0);
        assert_eq!(rt.state.last().copied(), Some(expected));
        assert!(!rt.keyboard_cues());
    }
    assert_eq!(rt.state.len(), 2);

    // 2. Unidentified mask key (e.g. Windows 0xE8) before Modifiers(none) still disarms at rest.
    send_mods(&mut rt, alt);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    rt.frame(0.0);
    assert!(!send(&mut rt, None, alt, true, None));
    assert!(!send(&mut rt, None, alt, false, None));
    send_mods(&mut rt, none);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    rt.frame(0.0);
    assert_eq!(rt.state.len(), 2, "0xE8 before Modifiers(none) must keep Alt tap disarmed");
    assert!(!rt.keyboard_cues());

    // 3. Unidentified mask key between queued Modifiers(none) and Alt release also disarms.
    send_mods(&mut rt, alt);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    rt.frame(0.0);
    assert!(send_mods(&mut rt, none));
    assert!(!send(&mut rt, None, none, true, None));
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    rt.frame(0.0);
    assert_eq!(rt.state.len(), 2, "0xE8 between Modifiers(none) and Alt up must disarm");
    assert!(!rt.keyboard_cues());

    // 4. Dropped key-up (only Modifiers(none) arrives before the frame) hides cues without firing.
    send_mods(&mut rt, alt);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    rt.frame(0.0);
    assert!(send_mods(&mut rt, none));
    rt.frame(0.0);
    assert_eq!(rt.state.len(), 2, "Modifiers(none) alone must not activate the menu bar");
    assert!(!rt.keyboard_cues());

    // 5. Alt+Tab focus loss between Modifiers(none) and a late Alt release does not fire.
    rt.window_focus(true);
    rt.frame(0.0);
    send_mods(&mut rt, alt);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    rt.frame(0.0);
    assert!(send_mods(&mut rt, none));
    rt.window_focus(false);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    rt.frame(0.0);
    assert_eq!(rt.state.len(), 2, "Alt+Tab blur must block a trailing Alt release");
    assert!(!rt.keyboard_cues());

    // 6. Alt+key and AltGr stay disarmed across the at-rest release.
    rt.window_focus(true);
    rt.frame(0.0);
    send_mods(&mut rt, alt);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), alt, true, None);
    rt.frame(0.0);
    send(&mut rt, Some(PhysicalKeyCode::KeyF), alt, true, None);
    send(&mut rt, Some(PhysicalKeyCode::KeyF), alt, false, None);
    rt.frame(0.0);
    send_mods(&mut rt, none);
    send(&mut rt, Some(PhysicalKeyCode::AltLeft), none, false, None);
    rt.frame(0.0);
    assert_eq!(rt.state.len(), 2, "Alt+key must not activate the menu bar");
    assert!(!rt.keyboard_cues());

    send(&mut rt, Some(PhysicalKeyCode::AltRight), none, true, Some(Modifier::AltGraph));
    rt.frame(0.0);
    send_mods(&mut rt, none);
    send(&mut rt, Some(PhysicalKeyCode::AltRight), none, false, Some(Modifier::AltGraph));
    rt.frame(0.0);
    assert_eq!(rt.state.len(), 2, "AltGr must not activate the menu bar");
    assert!(!rt.keyboard_cues());

    // 7. Windows without a menu bar do not request an extra frame when Alt clears at rest.
    let mut plain = Runtime::new((), |_, _| el().size(100.0, 100.0), (100.0, 100.0), Env::default());
    plain.frame(0.0);
    {
        let (core, mut app) = plain.split_mut();
        modifiers_core(core, &mut app, alt);
        keyboard_core_with_modifier(
            core,
            &mut app,
            KeyInput {
                physical: Some(PhysicalKeyCode::AltLeft),
                logical: None,
                base: None,
                mods: alt,
                pressed: true,
                repeat: false,
                unhandled: None,
                text: None,
                consumed_mods: Mods::default(),
            },
            None,
        );
    }
    plain.frame(0.0);
    let (core, mut app) = plain.split_mut();
    assert!(!modifiers_core(core, &mut app, none));
}
