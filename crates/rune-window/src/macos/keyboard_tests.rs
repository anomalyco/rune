//! Unit tests for packed macOS physical modifier tracking and `flagsChanged:` transitions.

use rune_alloc::SmallBuf;

use super::super::DEVICE_ID;
use super::{PhysicalModifiers, flags_changed_for_scancode};
use crate::event::{ElementState, Modifiers, WindowEvent};
use crate::keyboard::{Key, KeyCode, KeyLocation, ModifiersKeys, ModifiersState, NamedKey, PhysicalKey};

const SC_SUPER_RIGHT: u16 = 0x36;
const SC_SUPER_LEFT: u16 = 0x37;
const SC_SHIFT_LEFT: u16 = 0x38;
const SC_CAPS_LOCK: u16 = 0x39;
const SC_ALT_LEFT: u16 = 0x3a;
const SC_CONTROL_LEFT: u16 = 0x3b;
const SC_SHIFT_RIGHT: u16 = 0x3c;
const SC_ALT_RIGHT: u16 = 0x3d;
const SC_CONTROL_RIGHT: u16 = 0x3e;
const SC_FN: u16 = 0x3f;

fn mods(state: ModifiersState) -> Modifiers {
    Modifiers::new(state, ModifiersKeys::empty())
}

fn summarize(events: SmallBuf<WindowEvent, 2>) -> Vec<(KeyCode, KeyLocation, ElementState)> {
    assert!(!events.spilled(), "flagsChanged: events must stay inline");
    events
        .into_iter()
        .map(|ev| match ev {
            WindowEvent::KeyboardInput { device_id, event, is_synthetic, .. } => {
                assert_eq!(device_id, DEVICE_ID);
                assert!(!is_synthetic);
                assert!(!event.repeat);
                let PhysicalKey::Code(code) = event.physical_key else {
                    panic!("expected identified physical key, got {:?}", event.physical_key);
                };
                (code, event.location, event.state)
            }
            other => panic!("unexpected event: {other:?}"),
        })
        .collect()
}

#[test]
fn physical_modifiers_pack_independently_in_one_byte() {
    assert_eq!(size_of::<PhysicalModifiers>(), 1);
    assert_eq!(align_of::<PhysicalModifiers>(), 1);

    let mut phys = PhysicalModifiers::default();
    assert_eq!(phys.0, 0);

    let ctrl = Key::Named(NamedKey::Control);
    let shift = Key::Named(NamedKey::Shift);
    let alt = Key::Named(NamedKey::Alt);
    let sup = Key::Named(NamedKey::Super);
    let enter = Key::Named(NamedKey::Enter);

    phys.set(&ctrl, 0xff);
    phys.set(&shift, PhysicalModifiers::RIGHT);
    phys.set(&alt, PhysicalModifiers::LEFT);
    phys.set(&sup, PhysicalModifiers::LEFT | PhysicalModifiers::RIGHT);
    phys.set(&enter, PhysicalModifiers::LEFT);

    assert_eq!(phys.get(&ctrl), PhysicalModifiers::LEFT | PhysicalModifiers::RIGHT);
    assert_eq!(phys.get(&shift), PhysicalModifiers::RIGHT);
    assert_eq!(phys.get(&alt), PhysicalModifiers::LEFT);
    assert_eq!(phys.get(&sup), PhysicalModifiers::LEFT | PhysicalModifiers::RIGHT);
    assert_eq!(phys.get(&enter), 0);
    assert_eq!(phys.0, 0b11_01_10_11);

    phys.set(&alt, 0);
    assert_eq!(phys.0, 0b11_00_10_11);
    assert_eq!(phys.get(&ctrl), PhysicalModifiers::LEFT | PhysicalModifiers::RIGHT);
    assert_eq!(phys.get(&shift), PhysicalModifiers::RIGHT);
    assert_eq!(phys.get(&sup), PhysicalModifiers::LEFT | PhysicalModifiers::RIGHT);
}

#[test]
fn flags_changed_ignores_zero_and_non_modifier_scancodes() {
    let mut phys = PhysicalModifiers::default();
    for sc in [0, SC_CAPS_LOCK, SC_FN] {
        let events = flags_changed_for_scancode(sc, mods(ModifiersState::SHIFT), &mut phys);
        assert!(events.is_empty());
        assert!(!events.spilled());
        assert_eq!(phys, PhysicalModifiers::default());
    }
}

#[test]
fn flags_changed_handles_independent_and_simultaneous_sides() {
    let cases = [
        (SC_CONTROL_LEFT, SC_CONTROL_RIGHT, KeyCode::ControlLeft, KeyCode::ControlRight, ModifiersState::CONTROL),
        (SC_SHIFT_LEFT, SC_SHIFT_RIGHT, KeyCode::ShiftLeft, KeyCode::ShiftRight, ModifiersState::SHIFT),
        (SC_ALT_LEFT, SC_ALT_RIGHT, KeyCode::AltLeft, KeyCode::AltRight, ModifiersState::ALT),
        (SC_SUPER_LEFT, SC_SUPER_RIGHT, KeyCode::SuperLeft, KeyCode::SuperRight, ModifiersState::SUPER),
    ];

    for (sc_l, sc_r, code_l, code_r, flag) in cases {
        let mut phys = PhysicalModifiers::default();
        let active = mods(flag);
        let empty = mods(ModifiersState::empty());

        // Press left, repeat left while held, press right, release left, release right.
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_l, active, &mut phys)),
            vec![(code_l, KeyLocation::Left, ElementState::Pressed)],
        );
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_l, active, &mut phys)),
            vec![(code_l, KeyLocation::Left, ElementState::Pressed)],
        );
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_r, active, &mut phys)),
            vec![(code_r, KeyLocation::Right, ElementState::Pressed)],
        );
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_l, active, &mut phys)),
            vec![(code_l, KeyLocation::Left, ElementState::Released)],
        );
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_r, empty, &mut phys)),
            vec![(code_r, KeyLocation::Right, ElementState::Released)],
        );
        assert_eq!(phys, PhysicalModifiers::default());

        // Simultaneous release emits both left and right without spilling inline storage.
        let _ = flags_changed_for_scancode(sc_l, active, &mut phys);
        let _ = flags_changed_for_scancode(sc_r, active, &mut phys);
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_l, empty, &mut phys)),
            vec![
                (code_l, KeyLocation::Left, ElementState::Released),
                (code_r, KeyLocation::Right, ElementState::Released),
            ],
        );
        assert_eq!(phys, PhysicalModifiers::default());
        assert!(flags_changed_for_scancode(sc_l, empty, &mut phys).is_empty());
    }
}

#[test]
fn flags_changed_keeps_other_modifiers_isolated() {
    let mut phys = PhysicalModifiers::default();
    let mut active = ModifiersState::empty();
    for (sc, flag) in [
        (SC_CONTROL_LEFT, ModifiersState::CONTROL),
        (SC_SHIFT_RIGHT, ModifiersState::SHIFT),
        (SC_ALT_LEFT, ModifiersState::ALT),
        (SC_SUPER_RIGHT, ModifiersState::SUPER),
    ] {
        active.insert(flag);
        let _ = flags_changed_for_scancode(sc, mods(active), &mut phys);
    }
    active.remove(ModifiersState::SHIFT);
    assert_eq!(
        summarize(flags_changed_for_scancode(SC_SHIFT_RIGHT, mods(active), &mut phys)),
        vec![(KeyCode::ShiftRight, KeyLocation::Right, ElementState::Released)],
    );
    assert_eq!(phys.get(&Key::Named(NamedKey::Control)), PhysicalModifiers::LEFT);
    assert_eq!(phys.get(&Key::Named(NamedKey::Shift)), 0);
    assert_eq!(phys.get(&Key::Named(NamedKey::Alt)), PhysicalModifiers::LEFT);
    assert_eq!(phys.get(&Key::Named(NamedKey::Super)), PhysicalModifiers::RIGHT);
}

#[test]
fn appkit_swallowed_ctrl_key_down_matches_tab_and_escape_only() {
    use rune_objc::app_kit::{NSEventModifierFlags, NSEventType};

    use super::super::send_event::is_appkit_swallowed_ctrl_key_down;

    let ctrl = NSEventModifierFlags::Control;
    let shift = NSEventModifierFlags::Shift;
    let opt = NSEventModifierFlags::Option;
    let cmd = NSEventModifierFlags::Command;
    let none = NSEventModifierFlags::empty();

    // Hardware kVK_Tab (0x30) and kVK_Escape (0x35) with Control and without Command.
    assert!(is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x30, Some("\t")));
    assert!(is_appkit_swallowed_ctrl_key_down(
        NSEventType::KeyDown,
        ctrl | shift,
        0x30,
        Some("\u{19}"),
    ));
    assert!(is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl | opt, 0x30, None));
    assert!(is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x35, Some("\u{1b}")));

    // Layout-remapped Tab, BackTab, and Escape characters under a non-standard key code.
    assert!(is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x00, Some("\t")));
    assert!(is_appkit_swallowed_ctrl_key_down(
        NSEventType::KeyDown,
        ctrl | shift,
        0x00,
        Some("\u{19}"),
    ));
    assert!(is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x00, Some("\u{1b}")));

    // Control-letter chords whose `characters` are \t, \x1b, \x19 must not match via
    // `charactersIgnoringModifiers`.
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x22, Some("i")));
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x21, Some("[")));
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x10, Some("y")));

    // Command-modified, unmodified/Shift-only, and non-KeyDown events stay untouched.
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, cmd, 0x30, Some("\t")));
    assert!(!is_appkit_swallowed_ctrl_key_down(
        NSEventType::KeyDown,
        ctrl | cmd,
        0x30,
        Some("\t"),
    ));
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, none, 0x30, Some("\t")));
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, shift, 0x30, Some("\u{19}")));
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyUp, ctrl, 0x30, Some("\t")));
}
