use super::*;
use crate::{ChordMod, KeyPlatform, KeySide, Modifier};

#[test]
fn double_tap_fires_within_window_and_emits_release_for_hold_to_talk() {
    let mut state = State::Idle;
    let target = ShortcutModifier::RightAlt;
    let window = 350;

    // First tap: down at 100, up at 150.
    assert!(step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::RightAlt, at_ms: 100, other_modifiers_held: false }).is_empty());
    assert_eq!(state, State::FirstDown { key: ShortcutModifier::RightAlt });
    // OS auto-repeat while first press is held does nothing.
    assert!(step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::RightAlt, at_ms: 130, other_modifiers_held: false }).is_empty());
    assert_eq!(state, State::FirstDown { key: ShortcutModifier::RightAlt });

    assert!(step(&mut state, target, window, Event::ModifierUp { key: ShortcutModifier::RightAlt, at_ms: 150 }).is_empty());
    assert_eq!(state, State::FirstUp { key: ShortcutModifier::RightAlt, at_ms: 150 });

    // Second tap at exact boundary (150 + 350 = 500): fires Pressed!
    let effects: Vec<_> = step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::RightAlt, at_ms: 500, other_modifiers_held: false }).into_iter().collect();
    assert_eq!(effects, vec![Effect::Emit(ShortcutPhase::Pressed)]);
    assert_eq!(state, State::SecondDown { key: ShortcutModifier::RightAlt });

    // Hold-to-talk after double-tap: auto-repeats and unrelated keys do not cancel the active hold.
    assert!(step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::RightAlt, at_ms: 800, other_modifiers_held: false }).is_empty());
    assert!(step(&mut state, target, window, Event::OtherKeyDown).is_empty());
    assert_eq!(state, State::SecondDown { key: ShortcutModifier::RightAlt });

    // Releasing the modifier ends the hold with Released.
    let effects: Vec<_> = step(&mut state, target, window, Event::ModifierUp { key: ShortcutModifier::RightAlt, at_ms: 1800 }).into_iter().collect();
    assert_eq!(effects, vec![Effect::Emit(ShortcutPhase::Released)]);
    assert_eq!(state, State::Idle);
}

#[test]
fn timeout_expired_starts_fresh_first_tap_without_firing() {
    let mut state = State::Idle;
    let target = ShortcutModifier::Alt;
    let window = 350;

    step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftAlt, at_ms: 0, other_modifiers_held: false });
    step(&mut state, target, window, Event::ModifierUp { key: ShortcutModifier::LeftAlt, at_ms: 50 });
    assert_eq!(state, State::FirstUp { key: ShortcutModifier::LeftAlt, at_ms: 50 });

    // 351 ms after FirstUp: expired! Becomes a fresh FirstDown so a quick follow-up tap fires.
    let effects = step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::RightAlt, at_ms: 401, other_modifiers_held: false });
    assert!(effects.is_empty());
    assert_eq!(state, State::FirstDown { key: ShortcutModifier::RightAlt });

    step(&mut state, target, window, Event::ModifierUp { key: ShortcutModifier::RightAlt, at_ms: 450 });
    let effects: Vec<_> = step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftAlt, at_ms: 600, other_modifiers_held: false }).into_iter().collect();
    assert_eq!(effects, vec![Effect::Emit(ShortcutPhase::Pressed)]);
}

#[test]
fn intervening_key_cancels_in_first_down_and_first_up() {
    let mut state = State::Idle;
    let target = ShortcutModifier::Alt;
    let window = 350;

    // Chord while held (e.g. Alt+Tab): enters CancelledDown so releasing Alt returns to Idle, not FirstUp.
    step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftAlt, at_ms: 0, other_modifiers_held: false });
    step(&mut state, target, window, Event::OtherKeyDown);
    assert_eq!(state, State::CancelledDown { key: ShortcutModifier::LeftAlt });
    step(&mut state, target, window, Event::ModifierUp { key: ShortcutModifier::LeftAlt, at_ms: 80 });
    assert_eq!(state, State::Idle);
    // Next tap is a fresh FirstDown, never a second tap.
    assert!(step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftAlt, at_ms: 120, other_modifiers_held: false }).is_empty());
    assert_eq!(state, State::FirstDown { key: ShortcutModifier::LeftAlt });

    // Intervening key between tap 1 and tap 2 cancels FirstUp.
    step(&mut state, target, window, Event::ModifierUp { key: ShortcutModifier::LeftAlt, at_ms: 150 });
    assert_eq!(state, State::FirstUp { key: ShortcutModifier::LeftAlt, at_ms: 150 });
    step(&mut state, target, window, Event::OtherKeyDown);
    assert_eq!(state, State::Idle);
    assert!(step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftAlt, at_ms: 200, other_modifiers_held: false }).is_empty());
    assert_eq!(state, State::FirstDown { key: ShortcutModifier::LeftAlt });
}

#[test]
fn side_specific_target_ignores_opposite_side_and_cancels_pending_first_up() {
    let mut state = State::Idle;
    let target = ShortcutModifier::RightCtrl;
    let window = 350;

    // LeftCtrl alone never starts RightCtrl.
    step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftCtrl, at_ms: 0, other_modifiers_held: false });
    assert_eq!(state, State::Idle);

    // RightCtrl tap followed by LeftCtrl cancels FirstUp.
    step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::RightCtrl, at_ms: 10, other_modifiers_held: false });
    step(&mut state, target, window, Event::ModifierUp { key: ShortcutModifier::RightCtrl, at_ms: 40 });
    assert_eq!(state, State::FirstUp { key: ShortcutModifier::RightCtrl, at_ms: 40 });
    step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftCtrl, at_ms: 100, other_modifiers_held: false });
    assert_eq!(state, State::Idle);
}

#[test]
fn other_modifier_held_prevents_starting_or_completing_double_tap() {
    let mut state = State::Idle;
    let target = ShortcutModifier::Shift;
    let window = 350;

    // Shift pressed while Cmd is held does not arm FirstDown.
    step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftShift, at_ms: 0, other_modifiers_held: true });
    assert_eq!(state, State::Idle);

    // Clean first tap, then second tap while another modifier is held cancels instead of firing.
    step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftShift, at_ms: 10, other_modifiers_held: false });
    step(&mut state, target, window, Event::ModifierUp { key: ShortcutModifier::LeftShift, at_ms: 40 });
    let effects = step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftShift, at_ms: 100, other_modifiers_held: true });
    assert!(effects.is_empty());
    assert_eq!(state, State::Idle);
}

#[test]
fn cancel_while_second_down_synthesizes_release() {
    let mut state = State::Idle;
    let target = ShortcutModifier::Super;
    let window = 350;

    step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftSuper, at_ms: 0, other_modifiers_held: false });
    step(&mut state, target, window, Event::ModifierUp { key: ShortcutModifier::LeftSuper, at_ms: 30 });
    assert_eq!(
        step(&mut state, target, window, Event::ModifierDown { key: ShortcutModifier::LeftSuper, at_ms: 100, other_modifiers_held: false }).into_iter().collect::<Vec<_>>(),
        vec![Effect::Emit(ShortcutPhase::Pressed)]
    );
    assert_eq!(
        step(&mut state, target, window, Event::Cancel).into_iter().collect::<Vec<_>>(),
        vec![Effect::Emit(ShortcutPhase::Released)]
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn bank_checks_conflicts_tracks_multiple_modifiers_and_widens_32bit_timestamps() {
    let mut bank = DoubleTapBank::default();
    let left_alt = ShortcutId(1);
    let right_alt = ShortcutId(2);
    bank.register(left_alt, DoublePress::new(ShortcutModifier::LeftAlt)).unwrap();
    bank.register(right_alt, DoublePress::new(ShortcutModifier::RightAlt)).unwrap();
    // Side-agnostic Alt overlaps both LeftAlt and RightAlt.
    assert_eq!(bank.register(ShortcutId(3), DoublePress::new(ShortcutModifier::Alt)), Err(ShortcutError::Conflict));
    assert!(matches!(
        bank.register(ShortcutId(4), DoublePress::new(ShortcutModifier::Shift).within(Duration::ZERO)),
        Err(ShortcutError::InvalidAccelerator(_))
    ));

    // Simulate 32-bit tick wraparound across u32::MAX -> 100.
    let mut seen = Vec::new();
    let t0 = bank.widen_ms(u32::MAX - 50);
    bank.on_modifier_key(ShortcutModifier::RightAlt, true, t0, &mut |id, phase| seen.push((id, phase)));
    let t1 = bank.widen_ms(u32::MAX - 10);
    bank.on_modifier_key(ShortcutModifier::RightAlt, false, t1, &mut |id, phase| seen.push((id, phase)));
    let t2 = bank.widen_ms(100);
    bank.on_modifier_key(ShortcutModifier::RightAlt, true, t2, &mut |id, phase| seen.push((id, phase)));
    assert_eq!(seen, vec![(right_alt, ShortcutPhase::Pressed)]);

    // Unregistering while held in SecondDown reports that a synthetic Released is needed.
    assert_eq!(bank.unregister(right_alt), Ok(true));
    assert_eq!(bank.unregister(left_alt), Ok(false));
    assert!(bank.is_empty());
}

#[test]
fn modifier_parsing_conversions_and_platform_translation_helpers() {
    assert_eq!("right_option".parse::<ShortcutModifier>(), Ok(ShortcutModifier::RightAlt));
    assert_eq!("ralt".parse::<ShortcutModifier>(), Ok(ShortcutModifier::RightAlt));
    assert_eq!("Option".parse::<ShortcutModifier>(), Ok(ShortcutModifier::Alt));
    assert_eq!("left-ctrl".parse::<ShortcutModifier>(), Ok(ShortcutModifier::LeftCtrl));
    assert_eq!("cmd".parse::<ShortcutModifier>(), Ok(ShortcutModifier::Super));
    assert_eq!(ShortcutModifier::RightAlt.side(), Some(KeySide::Right));
    assert_eq!(ShortcutModifier::Alt.side(), None);
    assert_eq!(ShortcutModifier::from_chord_mod_on(ChordMod::Primary, KeyPlatform::Mac), Some(ShortcutModifier::Super));
    assert_eq!(ShortcutModifier::from_chord_mod_on(ChordMod::Primary, KeyPlatform::Windows), Some(ShortcutModifier::Ctrl));
    assert_eq!(ShortcutModifier::from_chord_mod_on(ChordMod::Hyper, KeyPlatform::Linux), None);
    assert_eq!(ShortcutModifier::from_modifier(Modifier::AltRight), Some(ShortcutModifier::RightAlt));
    assert_eq!(ShortcutModifier::from_modifier(Modifier::Fn), None);

    // Carbon event kinds.
    assert_eq!(carbon_event_phase(5), Some(ShortcutPhase::Pressed));
    assert_eq!(carbon_event_phase(6), Some(ShortcutPhase::Released));
    assert_eq!(carbon_event_phase(99), None);

    // macOS NSEventTypeFlagsChanged decoding (device-dependent + fallback).
    assert_eq!(macos_flags_changed(61, (1 << 19) | 0x0040), Some((ShortcutModifier::RightAlt, true, false)));
    assert_eq!(macos_flags_changed(61, 0), Some((ShortcutModifier::RightAlt, false, false)));
    // Left Option still held when Right Option is pressed -> other_mods_held is true.
    assert_eq!(macos_flags_changed(61, (1 << 19) | 0x0020 | 0x0040), Some((ShortcutModifier::RightAlt, true, true)));
    // Command also held -> other_mods_held is true.
    assert_eq!(macos_flags_changed(58, (1 << 19) | (1 << 20) | 0x0020), Some((ShortcutModifier::LeftAlt, true, true)));
    // Synthetic event without device bits falls back to generic flag.
    assert_eq!(macos_flags_changed(56, 1 << 17), Some((ShortcutModifier::LeftShift, true, false)));
    assert_eq!(macos_flags_changed(49, 0), None);

    // Win32 virtual keys.
    assert_eq!(win32_vk_to_modifier(0xA5), Some(ShortcutModifier::RightAlt));
    assert_eq!(win32_vk_to_modifier(0xA3), Some(ShortcutModifier::RightCtrl));
    assert_eq!(win32_vk_to_modifier(0x5B), Some(ShortcutModifier::LeftSuper));
    assert_eq!(win32_vk_to_modifier(0x20), None);

    // X11 GetKeyboardMapping keysyms.
    let syms = [0u32, 0, 0xffe1, 0, 0xffea, 0, 0xffe4, 0, 0xffeb, 0];
    assert_eq!(
        x11_modifier_keycodes(50, 2, &syms),
        vec![
            (51, ShortcutModifier::LeftShift),
            (52, ShortcutModifier::RightAlt),
            (53, ShortcutModifier::RightCtrl),
            (54, ShortcutModifier::LeftSuper),
        ]
    );
    assert!(x11_modifier_keycodes(8, 0, &syms).is_empty());
}
