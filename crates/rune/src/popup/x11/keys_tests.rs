use super::*;
use crate::{Key, KeyEvent, Mods, PhysicalKeyCode};

#[test]
fn translates_x11_escape_arrows_enter_space_shift_tab_and_typeahead() {
    let esc = translate_x11_key(9, Some(0xFF1B), Some(0xFF1B), 0, true);
    assert_eq!(esc.physical, Some(PhysicalKeyCode::Escape));
    assert_eq!(
        esc.logical,
        Some(KeyEvent {
            key: Key::Escape,
            mods: Mods::default()
        })
    );
    assert_eq!(esc.text, None);

    let down = translate_x11_key(116, Some(0xFF54), Some(0xFF54), 0, true);
    assert_eq!(down.physical, Some(PhysicalKeyCode::ArrowDown));
    assert_eq!(down.logical.as_ref().map(|e| &e.key), Some(&Key::Down));

    let shift_tab = translate_x11_key(23, Some(0xFE20), Some(0xFF09), 1 << 0, true);
    assert_eq!(shift_tab.physical, Some(PhysicalKeyCode::Tab));
    assert_eq!(shift_tab.logical.as_ref().map(|e| &e.key), Some(&Key::Tab));
    assert!(shift_tab.mods.shift);

    let space = translate_x11_key(65, Some(0x0020), Some(0x0020), 0, true);
    assert_eq!(
        space.logical.as_ref().map(|e| &e.key),
        Some(&Key::Text(" ".into()))
    );
    assert_eq!(space.text.as_deref(), Some(" "));

    // Ctrl+C maps to Key::Command('c') on Linux/X11.
    let ctrl_c = translate_x11_key(54, Some(b'c' as u32), Some(b'c' as u32), 1 << 2, true);
    assert!(ctrl_c.mods.ctrl && ctrl_c.mods.cmd);
    assert_eq!(
        ctrl_c.logical.as_ref().map(|e| &e.key),
        Some(&Key::Command('c'))
    );

    // Unicode keysym (0x0100_0000 | codepoint) translates cleanly.
    let euro = translate_x11_key(26, Some(0x0100_20AC), Some(b'e' as u32), 1 << 7, true);
    assert_eq!(euro.text.as_deref(), Some("€"));
    assert!(euro.modifier_state.alt_graph());
}

#[test]
fn keyboard_mapping_lookup_respects_shift_and_caps_lock() {
    // 2 keycodes starting at 38 ('a', '1'), 2 keysyms per keycode.
    let table = [b'a' as u32, b'A' as u32, b'1' as u32, b'!' as u32];
    assert_eq!(
        lookup_x11_keysym(38, 2, &table, 38, false, false),
        (Some(b'a' as u32), Some(b'a' as u32))
    );
    assert_eq!(
        lookup_x11_keysym(38, 2, &table, 38, true, false),
        (Some(b'A' as u32), Some(b'a' as u32))
    );
    assert_eq!(
        lookup_x11_keysym(38, 2, &table, 38, true, true),
        (Some(b'a' as u32), Some(b'a' as u32))
    );
    // CapsLock does not shift digits.
    assert_eq!(
        lookup_x11_keysym(38, 2, &table, 39, false, true),
        (Some(b'1' as u32), Some(b'1' as u32))
    );
    assert_eq!(
        lookup_x11_keysym(38, 2, &table, 39, true, true),
        (Some(b'!' as u32), Some(b'1' as u32))
    );
}

#[test]
fn focus_out_classifier_ignores_grab_and_pointer_artifacts() {
    // Normal ANCESTOR / NONLINEAR focus loss dismisses.
    assert!(should_dismiss_on_x11_focus_out(0, 0)); // NORMAL + ANCESTOR
    assert!(should_dismiss_on_x11_focus_out(0, 3)); // NORMAL + NONLINEAR
    assert!(should_dismiss_on_x11_focus_out(3, 3)); // WHILE_GRABBED + NONLINEAR
    // Grab / Ungrab transitions (1, 2) and INFERIOR / POINTER / NONE details do NOT dismiss!
    assert!(!should_dismiss_on_x11_focus_out(1, 0)); // GRAB
    assert!(!should_dismiss_on_x11_focus_out(2, 0)); // UNGRAB
    assert!(!should_dismiss_on_x11_focus_out(0, 2)); // INFERIOR
    assert!(!should_dismiss_on_x11_focus_out(0, 5)); // POINTER
    assert!(!should_dismiss_on_x11_focus_out(0, 7)); // NONE
}