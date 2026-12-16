use super::*;
use crate::{Key, KeyEvent, Mods, PhysicalKeyCode};

#[test]
fn translates_x11_escape_arrows_enter_space_shift_tab_and_typeahead() {
    let esc = translate_x11_key(9, Some(0xFF1B), Some(0xFF1B), 0, true, &mut 0);
    assert_eq!(esc.physical, Some(PhysicalKeyCode::Escape));
    assert_eq!(
        esc.logical,
        Some(KeyEvent {
            key: Key::Escape,
            mods: Mods::default()
        })
    );
    assert_eq!(esc.text, None);

    let down = translate_x11_key(116, Some(0xFF54), Some(0xFF54), 0, true, &mut 0);
    assert_eq!(down.physical, Some(PhysicalKeyCode::ArrowDown));
    assert_eq!(down.logical.as_ref().map(|e| &e.key), Some(&Key::Down));

    let shift_tab = translate_x11_key(23, Some(0xFE20), Some(0xFF09), 1 << 0, true, &mut 0);
    assert_eq!(shift_tab.physical, Some(PhysicalKeyCode::Tab));
    assert_eq!(shift_tab.logical.as_ref().map(|e| &e.key), Some(&Key::Tab));
    assert!(shift_tab.mods.shift);

    let space = translate_x11_key(65, Some(0x0020), Some(0x0020), 0, true, &mut 0);
    assert_eq!(
        space.logical.as_ref().map(|e| &e.key),
        Some(&Key::Text(" ".into()))
    );
    assert_eq!(space.text.as_deref(), Some(" "));

    // Ctrl+C maps to Key::Command('c') on Linux/X11.
    let ctrl_c = translate_x11_key(54, Some(b'c' as u32), Some(b'c' as u32), 1 << 2, true, &mut 0);
    assert!(ctrl_c.mods.ctrl && ctrl_c.mods.cmd);
    assert_eq!(
        ctrl_c.logical.as_ref().map(|e| &e.key),
        Some(&Key::Command('c'))
    );

    // Unicode keysym (0x0100_0000 | codepoint) translates cleanly.
    let euro = translate_x11_key(26, Some(0x0100_20AC), Some(b'e' as u32), 1 << 7, true, &mut 0);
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

#[test]
fn x11_modifier_key_press_and_release_apply_post_transition_mask_without_sticking() {
    use crate::{KeyModifierState, Modifier};

    let none = Mods::default();

    // Left & right Shift: X11 reports 0 on press and SHIFT on release.
    for (keycode, sym, expected_phys, expected_mod) in [
        (50, 0xFFE1, PhysicalKeyCode::ShiftLeft, Modifier::ShiftLeft),
        (
            62,
            0xFFE2,
            PhysicalKeyCode::ShiftRight,
            Modifier::ShiftRight,
        ),
    ] {
        let mut held = 0u8;
        let down = translate_x11_key(keycode, Some(sym), Some(sym), 0, true, &mut held);
        assert_eq!(down.physical, Some(expected_phys));
        assert_eq!(down.logical_modifier, Some(expected_mod));
        assert_eq!(down.logical, None);
        assert!(down.mods.shift);
        assert!(!down.mods.ctrl && !down.mods.alt && !down.mods.logo && !down.mods.cmd);

        let up = translate_x11_key(keycode, Some(sym), Some(sym), X11_MOD_SHIFT, false, &mut held);
        assert_eq!(up.mods, none);
        assert_eq!(up.modifier_state, KeyModifierState::default());
        assert_eq!(held, 0);
    }

    // Control sets/clears both `ctrl` and `cmd` while preserving held Shift and lock bits.
    let locks = X11_MOD_LOCK | X11_MOD_MOD2;
    let ctrl_down = translate_x11_key(
        37,
        Some(0xFFE3),
        Some(0xFFE3),
        X11_MOD_SHIFT | locks,
        true,
        &mut 0,
    );
    assert!(ctrl_down.mods.shift && ctrl_down.mods.ctrl && ctrl_down.mods.cmd);
    assert!(ctrl_down.modifier_state.caps_lock() && ctrl_down.modifier_state.num_lock());

    let ctrl_up = translate_x11_key(
        105,
        Some(0xFFE4),
        Some(0xFFE4),
        X11_MOD_SHIFT | X11_MOD_CONTROL | locks,
        false,
        &mut 0,
    );
    assert!(ctrl_up.mods.shift && !ctrl_up.mods.ctrl && !ctrl_up.mods.cmd);
    assert!(ctrl_up.modifier_state.caps_lock() && ctrl_up.modifier_state.num_lock());

    // Alt (MOD1) and Super (MOD4).
    let alt_down = translate_x11_key(64, Some(0xFFE9), Some(0xFFE9), 0, true, &mut 0);
    assert!(alt_down.mods.alt && !alt_down.modifier_state.alt_graph());
    let alt_up = translate_x11_key(108, Some(0xFFEA), Some(0xFFEA), X11_MOD_MOD1, false, &mut 0);
    assert_eq!(alt_up.mods, none);

    let super_down = translate_x11_key(133, Some(0xFFEB), Some(0xFFEB), 0, true, &mut 0);
    assert!(super_down.mods.logo);
    let super_up = translate_x11_key(134, Some(0xFFEC), Some(0xFFEC), X11_MOD_MOD4, false, &mut 0);
    assert_eq!(super_up.mods, none);

    // Physical AltRight mapped to ISO_Level3_Shift (AltGraph) toggles MOD5, not MOD1.
    let mut altgr_held = 0u8;
    let altgr_down = translate_x11_key(108, Some(0xFE03), Some(0xFE03), 0, true, &mut altgr_held);
    assert_eq!(altgr_down.physical, Some(PhysicalKeyCode::AltRight));
    assert_eq!(altgr_down.logical_modifier, Some(Modifier::AltGraph));
    assert!(!altgr_down.mods.alt);
    assert!(altgr_down.modifier_state.alt_graph());
    let altgr_up = translate_x11_key(
        108,
        Some(0xFE03),
        Some(0xFE03),
        X11_MOD_MOD5,
        false,
        &mut altgr_held,
    );
    assert!(!altgr_up.mods.alt);
    assert!(!altgr_up.modifier_state.alt_graph());
    assert_eq!(altgr_held, 0);

    // Remapped key (physical CapsLock -> Control_L) honors logical modifier.
    let mut caps_held = 0u8;
    let caps_ctrl_down =
        translate_x11_key(66, Some(0xFFE3), Some(0xFFE3), 0, true, &mut caps_held);
    assert!(caps_ctrl_down.mods.ctrl && caps_ctrl_down.mods.cmd);
    let caps_ctrl_up = translate_x11_key(
        66,
        Some(0xFFE3),
        Some(0xFFE3),
        X11_MOD_CONTROL,
        false,
        &mut caps_held,
    );
    assert_eq!(caps_ctrl_up.mods, none);
    assert_eq!(caps_held, 0);

    // Synthetic/unmapped keycode (physical = None) uses logical_modifier fallback.
    let mut held = 0u8;
    assert_eq!(
        post_transition_x11_mask(0, None, Some(Modifier::ShiftLeft), true, &mut held),
        X11_MOD_SHIFT
    );
    assert_eq!(
        post_transition_x11_mask(
            X11_MOD_SHIFT,
            None,
            Some(Modifier::ShiftLeft),
            false,
            &mut held,
        ),
        0
    );

    // Missing keysym (logical_modifier = None) falls back to physical keycode.
    assert_eq!(
        post_transition_x11_mask(0, Some(PhysicalKeyCode::ControlRight), None, true, &mut held),
        X11_MOD_CONTROL
    );
    assert_eq!(
        post_transition_x11_mask(
            X11_MOD_CONTROL,
            Some(PhysicalKeyCode::ControlRight),
            None,
            false,
            &mut held,
        ),
        0
    );

    // Non-modifier keys leave the mask untouched on press and release.
    let a_mask = X11_MOD_SHIFT | X11_MOD_LOCK;
    assert_eq!(
        post_transition_x11_mask(a_mask, Some(PhysicalKeyCode::KeyA), None, true, &mut held),
        a_mask
    );
    assert_eq!(
        post_transition_x11_mask(a_mask, Some(PhysicalKeyCode::KeyA), None, false, &mut held),
        a_mask
    );
}

#[test]
fn x11_dual_modifier_releases_keep_group_until_last_side_and_reconcile_drift() {
    let mut held = 0u8;

    // ShiftLeft down + ShiftRight down + ShiftLeft up -> shift stays true; ShiftRight up -> false.
    let sl_down = translate_x11_key(50, Some(0xFFE1), Some(0xFFE1), 0, true, &mut held);
    assert!(sl_down.mods.shift);
    let sr_down = translate_x11_key(62, Some(0xFFE2), Some(0xFFE2), X11_MOD_SHIFT, true, &mut held);
    assert!(sr_down.mods.shift);
    let sl_up = translate_x11_key(50, Some(0xFFE1), Some(0xFFE1), X11_MOD_SHIFT, false, &mut held);
    assert!(sl_up.mods.shift);
    let sr_up = translate_x11_key(62, Some(0xFFE2), Some(0xFFE2), X11_MOD_SHIFT, false, &mut held);
    assert!(!sr_up.mods.shift);
    assert_eq!(held, 0);

    // Same for Control, Alt, and Super pairs (and reverse release order).
    let pairs: [(u8, u32, u8, u32, u16, fn(Mods) -> bool); 3] = [
        (37, 0xFFE3, 105, 0xFFE4, X11_MOD_CONTROL, |m| m.ctrl && m.cmd),
        (64, 0xFFE9, 108, 0xFFEA, X11_MOD_MOD1, |m| m.alt),
        (133, 0xFFEB, 134, 0xFFEC, X11_MOD_MOD4, |m| m.logo),
    ];
    for (lkc, lsym, rkc, rsym, bit, active) in pairs {
        assert!(active(translate_x11_key(lkc, Some(lsym), Some(lsym), 0, true, &mut held).mods));
        assert!(active(translate_x11_key(rkc, Some(rsym), Some(rsym), bit, true, &mut held).mods));
        assert!(active(translate_x11_key(lkc, Some(lsym), Some(lsym), bit, false, &mut held).mods));
        assert!(!active(translate_x11_key(rkc, Some(rsym), Some(rsym), bit, false, &mut held).mods));
        assert_eq!(held, 0);
    }

    // Reverse order for Shift: releasing ShiftRight first keeps Shift active until ShiftLeft lifts.
    let _ = translate_x11_key(50, Some(0xFFE1), Some(0xFFE1), 0, true, &mut held);
    let _ = translate_x11_key(62, Some(0xFFE2), Some(0xFFE2), X11_MOD_SHIFT, true, &mut held);
    assert!(translate_x11_key(62, Some(0xFFE2), Some(0xFFE2), X11_MOD_SHIFT, false, &mut held).mods.shift);
    assert!(!translate_x11_key(50, Some(0xFFE1), Some(0xFFE1), X11_MOD_SHIFT, false, &mut held).mods.shift);

    // Non-modifier KeyPress with cleared group bit reconciles stale side bits after missed release.
    let _ = translate_x11_key(50, Some(0xFFE1), Some(0xFFE1), 0, true, &mut held);
    let _ = translate_x11_key(37, Some(0xFFE3), Some(0xFFE3), X11_MOD_SHIFT, true, &mut held);
    let _ = translate_x11_key(38, Some(b'a' as u32), Some(b'a' as u32), X11_MOD_CONTROL, true, &mut held);
    assert_eq!(held, HELD_CTRL_L);

    // Pressing ShiftRight with cleared X11 shift bit clears stale ShiftLeft first so release clears.
    held = HELD_SHIFT_L;
    assert!(translate_x11_key(62, Some(0xFFE2), Some(0xFFE2), 0, true, &mut held).mods.shift);
    assert!(!translate_x11_key(62, Some(0xFFE2), Some(0xFFE2), X11_MOD_SHIFT, false, &mut held).mods.shift);
    assert_eq!(held, 0);

    // Releasing when X11 already reports 0 never resurrects the modifier bit.
    held = HELD_SHIFT_L | HELD_SHIFT_R;
    assert!(!translate_x11_key(50, Some(0xFFE1), Some(0xFFE1), 0, false, &mut held).mods.shift);
    assert_eq!(held, 0);
}