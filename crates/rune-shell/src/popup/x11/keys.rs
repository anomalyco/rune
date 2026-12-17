//! Pure cross-platform X11 modifier, keysym, evdev keycode, and `FocusOut` classification helpers
//! for the native X11 `PopupHost` backend.

use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode};

// Core X11 `KeyButMask` modifier bit positions.
#[doc(hidden)] pub const X11_MOD_SHIFT: u16 = 1 << 0;
#[doc(hidden)] pub const X11_MOD_LOCK: u16 = 1 << 1;
#[doc(hidden)] pub const X11_MOD_CONTROL: u16 = 1 << 2;
#[doc(hidden)] pub const X11_MOD_MOD1: u16 = 1 << 3;
#[doc(hidden)] pub const X11_MOD_MOD2: u16 = 1 << 4;
#[doc(hidden)] pub const X11_MOD_MOD4: u16 = 1 << 6;
#[doc(hidden)] pub const X11_MOD_MOD5: u16 = 1 << 7;

// Per-side modifier tracking bits for core X11 `KeyButMask` (which collapses left/right pairs).
#[doc(hidden)] pub const HELD_SHIFT_L: u8 = 1 << 0;
#[doc(hidden)] pub const HELD_SHIFT_R: u8 = 1 << 1;
#[doc(hidden)] pub const HELD_CTRL_L: u8 = 1 << 2;
#[doc(hidden)] pub const HELD_CTRL_R: u8 = 1 << 3;
#[doc(hidden)] pub const HELD_ALT_L: u8 = 1 << 4;
#[doc(hidden)] pub const HELD_ALT_R: u8 = 1 << 5;
#[doc(hidden)] pub const HELD_SUPER_L: u8 = 1 << 6;
#[doc(hidden)] pub const HELD_SUPER_R: u8 = 1 << 7;

// Standard X11 FocusOut `NotifyMode` / `NotifyDetail` protocol values.
#[doc(hidden)] pub const X11_NOTIFY_MODE_NORMAL: u8 = 0;
#[doc(hidden)] pub const X11_NOTIFY_MODE_WHILE_GRABBED: u8 = 3;
#[doc(hidden)] pub const X11_NOTIFY_DETAIL_INFERIOR: u8 = 2;
#[doc(hidden)] pub const X11_NOTIFY_DETAIL_POINTER: u8 = 5;
#[doc(hidden)] pub const X11_NOTIFY_DETAIL_POINTER_ROOT: u8 = 6;
#[doc(hidden)] pub const X11_NOTIFY_DETAIL_NONE: u8 = 7;

#[doc(hidden)] pub const fn x11_modifier_key_bits(
    physical: Option<PhysicalKeyCode>,
    logical_modifier: Option<Modifier>,
) -> Option<(u16, u8, u8)> {
    match logical_modifier {
        Some(Modifier::ShiftLeft) => Some((X11_MOD_SHIFT, HELD_SHIFT_L, HELD_SHIFT_R)),
        Some(Modifier::ShiftRight) => Some((X11_MOD_SHIFT, HELD_SHIFT_R, HELD_SHIFT_L)),
        Some(Modifier::ControlLeft) => Some((X11_MOD_CONTROL, HELD_CTRL_L, HELD_CTRL_R)),
        Some(Modifier::ControlRight) => Some((X11_MOD_CONTROL, HELD_CTRL_R, HELD_CTRL_L)),
        Some(Modifier::AltLeft) => Some((X11_MOD_MOD1, HELD_ALT_L, HELD_ALT_R)),
        Some(Modifier::AltRight) => Some((X11_MOD_MOD1, HELD_ALT_R, HELD_ALT_L)),
        Some(Modifier::SuperLeft) => Some((X11_MOD_MOD4, HELD_SUPER_L, HELD_SUPER_R)),
        Some(Modifier::SuperRight) => Some((X11_MOD_MOD4, HELD_SUPER_R, HELD_SUPER_L)),
        Some(Modifier::AltGraph) => Some((X11_MOD_MOD5, 0, 0)),
        _ => match physical {
            Some(PhysicalKeyCode::ShiftLeft) => Some((X11_MOD_SHIFT, HELD_SHIFT_L, HELD_SHIFT_R)),
            Some(PhysicalKeyCode::ShiftRight) => Some((X11_MOD_SHIFT, HELD_SHIFT_R, HELD_SHIFT_L)),
            Some(PhysicalKeyCode::ControlLeft) => {
                Some((X11_MOD_CONTROL, HELD_CTRL_L, HELD_CTRL_R))
            }
            Some(PhysicalKeyCode::ControlRight) => {
                Some((X11_MOD_CONTROL, HELD_CTRL_R, HELD_CTRL_L))
            }
            Some(PhysicalKeyCode::AltLeft) => Some((X11_MOD_MOD1, HELD_ALT_L, HELD_ALT_R)),
            Some(PhysicalKeyCode::AltRight) => Some((X11_MOD_MOD1, HELD_ALT_R, HELD_ALT_L)),
            Some(PhysicalKeyCode::SuperLeft) => Some((X11_MOD_MOD4, HELD_SUPER_L, HELD_SUPER_R)),
            Some(PhysicalKeyCode::SuperRight) => Some((X11_MOD_MOD4, HELD_SUPER_R, HELD_SUPER_L)),
            _ => None,
        },
    }
}

/// Clears both side bits of any tracked modifier group whose core X11 `KeyButMask` bit is
/// already `0`, preventing stale state if a `KeyRelease` was missed outside the popup grab.
#[doc(hidden)] pub fn reconcile_x11_held_mod_sides(held_mod_sides: &mut u8, mask_bits: u16) {
    if (mask_bits & X11_MOD_SHIFT) == 0 {
        *held_mod_sides &= !(HELD_SHIFT_L | HELD_SHIFT_R);
    }
    if (mask_bits & X11_MOD_CONTROL) == 0 {
        *held_mod_sides &= !(HELD_CTRL_L | HELD_CTRL_R);
    }
    if (mask_bits & X11_MOD_MOD1) == 0 {
        *held_mod_sides &= !(HELD_ALT_L | HELD_ALT_R);
    }
    if (mask_bits & X11_MOD_MOD4) == 0 {
        *held_mod_sides &= !(HELD_SUPER_L | HELD_SUPER_R);
    }
}

/// Applies a modifier key's own press or release transition to a core X11 `KeyButMask` bitfield.
///
/// Core X11 `KeyPress` and `KeyRelease` events report the modifier state *before* the key
/// transition (pressing Shift carries `0`; releasing Shift still carries `SHIFT`). Callers keep
/// the raw pre-transition mask for `lookup_x11_keysym` and decode Rune's reported
/// `(Mods, KeyModifierState)` from this post-transition mask so modifiers do not lag or stick.
///
/// `held_mod_sides` tracks individual left/right modifier keys so releasing one side (such as
/// `ShiftLeft` while `ShiftRight` is still held) keeps the group bit set until the peer releases,
/// while reconciling against `mask_bits` so missed releases outside the grab cannot drift state.
#[doc(hidden)] pub fn post_transition_x11_mask(
    mask_bits: u16,
    physical: Option<PhysicalKeyCode>,
    logical_modifier: Option<Modifier>,
    pressed: bool,
    held_mod_sides: &mut u8,
) -> u16 {
    reconcile_x11_held_mod_sides(held_mod_sides, mask_bits);
    let Some((bit, side, peer)) = x11_modifier_key_bits(physical, logical_modifier) else {
        return mask_bits;
    };
    if pressed {
        *held_mod_sides |= side;
        mask_bits | bit
    } else {
        *held_mod_sides &= !side;
        if peer != 0 && (*held_mod_sides & peer) != 0 {
            mask_bits | bit
        } else {
            mask_bits & !bit
        }
    }
}

/// Decodes X11 `KeyButMask` bits into Rune `(Mods, KeyModifierState)`.
#[doc(hidden)] pub fn decode_x11_modifiers(mask_bits: u16) -> (Mods, KeyModifierState) {
    let ctrl = (mask_bits & X11_MOD_CONTROL) != 0;
    let mods = Mods {
        shift: (mask_bits & X11_MOD_SHIFT) != 0,
        ctrl,
        alt: (mask_bits & X11_MOD_MOD1) != 0,
        cmd: ctrl,
        logo: (mask_bits & X11_MOD_MOD4) != 0,
    };
    let state = KeyModifierState::default()
        .with_caps_lock((mask_bits & X11_MOD_LOCK) != 0)
        .with_num_lock((mask_bits & X11_MOD_MOD2) != 0)
        .with_alt_graph((mask_bits & X11_MOD_MOD5) != 0);
    (mods, state)
}

/// Decoded X11 key event ready for `BackendEvent::KeyboardKey`.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct TranslatedX11Key {
    pub physical: Option<PhysicalKeyCode>,
    pub logical: Option<KeyEvent>,
    pub text: Option<String>,
    pub consumed_mods: Mods,
    pub logical_modifier: Option<Modifier>,
    pub mods: Mods,
    pub modifier_state: KeyModifierState,
}

/// Maps an X11 evdev keycode (`evdev_scancode + 8`) to Rune's [`PhysicalKeyCode`].
#[doc(hidden)] pub const fn x11_keycode_to_physical(x11_keycode: u8) -> Option<PhysicalKeyCode> {
    use PhysicalKeyCode as P;
    let Some(evdev) = x11_keycode.checked_sub(8) else {
        return None;
    };
    Some(match evdev {
        1 => P::Escape,
        2 => P::Digit1,
        3 => P::Digit2,
        4 => P::Digit3,
        5 => P::Digit4,
        6 => P::Digit5,
        7 => P::Digit6,
        8 => P::Digit7,
        9 => P::Digit8,
        10 => P::Digit9,
        11 => P::Digit0,
        12 => P::Minus,
        13 => P::Equal,
        14 => P::Backspace,
        15 => P::Tab,
        16 => P::KeyQ,
        17 => P::KeyW,
        18 => P::KeyE,
        19 => P::KeyR,
        20 => P::KeyT,
        21 => P::KeyY,
        22 => P::KeyU,
        23 => P::KeyI,
        24 => P::KeyO,
        25 => P::KeyP,
        26 => P::BracketLeft,
        27 => P::BracketRight,
        28 => P::Enter,
        29 => P::ControlLeft,
        30 => P::KeyA,
        31 => P::KeyS,
        32 => P::KeyD,
        33 => P::KeyF,
        34 => P::KeyG,
        35 => P::KeyH,
        36 => P::KeyJ,
        37 => P::KeyK,
        38 => P::KeyL,
        39 => P::Semicolon,
        40 => P::Quote,
        41 => P::Backquote,
        42 => P::ShiftLeft,
        43 => P::Backslash,
        44 => P::KeyZ,
        45 => P::KeyX,
        46 => P::KeyC,
        47 => P::KeyV,
        48 => P::KeyB,
        49 => P::KeyN,
        50 => P::KeyM,
        51 => P::Comma,
        52 => P::Period,
        53 => P::Slash,
        54 => P::ShiftRight,
        55 => P::NumpadMultiply,
        56 => P::AltLeft,
        57 => P::Space,
        58 => P::CapsLock,
        59 => P::F1,
        60 => P::F2,
        61 => P::F3,
        62 => P::F4,
        63 => P::F5,
        64 => P::F6,
        65 => P::F7,
        66 => P::F8,
        67 => P::F9,
        68 => P::F10,
        69 => P::NumLock,
        70 => P::ScrollLock,
        71 => P::Numpad7,
        72 => P::Numpad8,
        73 => P::Numpad9,
        74 => P::NumpadSubtract,
        75 => P::Numpad4,
        76 => P::Numpad5,
        77 => P::Numpad6,
        78 => P::NumpadAdd,
        79 => P::Numpad1,
        80 => P::Numpad2,
        81 => P::Numpad3,
        82 => P::Numpad0,
        83 => P::NumpadDecimal,
        86 => P::IntlBackslash,
        87 => P::F11,
        88 => P::F12,
        96 => P::NumpadEnter,
        97 => P::ControlRight,
        98 => P::NumpadDivide,
        100 => P::AltRight,
        102 => P::Home,
        103 => P::ArrowUp,
        104 => P::PageUp,
        105 => P::ArrowLeft,
        106 => P::ArrowRight,
        107 => P::End,
        108 => P::ArrowDown,
        109 => P::PageDown,
        110 => P::Insert,
        111 => P::Delete,
        125 => P::SuperLeft,
        126 => P::SuperRight,
        127 => P::ContextMenu,
        _ => return None,
    })
}

/// Looks up `(effective_keysym, base_keysym)` for `keycode` in a `GetKeyboardMapping` table,
/// applying Shift and CapsLock level selection according to core X11 rules.
#[doc(hidden)] pub fn lookup_x11_keysym(
    min_keycode: u8,
    keysyms_per_keycode: u8,
    keysyms: &[u32],
    keycode: u8,
    shift: bool,
    caps_lock: bool,
) -> (Option<u32>, Option<u32>) {
    let per = usize::from(keysyms_per_keycode);
    if per == 0 || keycode < min_keycode {
        return (None, None);
    }
    let start = usize::from(keycode - min_keycode).saturating_mul(per);
    let Some(row) = keysyms.get(start..start.saturating_add(per)) else {
        return (None, None);
    };
    let s0 = row.first().copied().filter(|&k| k != 0);
    let s1 = row.get(1).copied().filter(|&k| k != 0);

    // Core X11 case rule: if s1 is absent and s0 is ASCII lowercase, synthesize uppercase for level 1.
    let upper_for = |sym: u32| -> u32 {
        if (0x61..=0x7A).contains(&sym) {
            sym - 0x20
        } else {
            sym
        }
    };
    let is_alpha = |sym: u32| (0x41..=0x5A).contains(&sym) || (0x61..=0x7A).contains(&sym);

    let effective = match (s0, s1) {
        (Some(base), Some(shifted)) => {
            let shifted_level = if caps_lock && is_alpha(base) {
                shift ^ caps_lock
            } else {
                shift
            };
            if shifted_level {
                Some(shifted)
            } else {
                Some(base)
            }
        }
        (Some(base), None) => {
            if (shift ^ caps_lock) && is_alpha(base) {
                Some(upper_for(base))
            } else {
                Some(base)
            }
        }
        (None, shifted) => shifted,
    };
    (effective, s0)
}

#[doc(hidden)] pub fn named_x11_keysym(sym: u32) -> Option<Key> {
    Some(match sym {
        0xFF08 => Key::Backspace,
        0xFF09 | 0xFE20 => Key::Tab, // XK_Tab | XK_ISO_Left_Tab
        0xFF0D | 0xFF8D => Key::Enter,
        0xFF1B => Key::Escape,
        0xFF50 | 0xFF95 => Key::Home,
        0xFF51 | 0xFF96 => Key::Left,
        0xFF52 | 0xFF97 => Key::Up,
        0xFF53 | 0xFF98 => Key::Right,
        0xFF54 | 0xFF99 => Key::Down,
        0xFF55 | 0xFF9A => Key::PageUp,
        0xFF56 | 0xFF9B => Key::PageDown,
        0xFF57 | 0xFF9C => Key::End,
        0xFF63 | 0xFF9E => Key::Insert,
        0xFF67 => Key::ContextMenu,
        0xFFFF | 0xFF9F => Key::Delete,
        0xFFBE..=0xFFD5 => Key::Function((sym - 0xFFBE + 1) as u8),
        _ => return None,
    })
}

#[doc(hidden)] pub const fn modifier_x11_keysym(sym: u32) -> Option<Modifier> {
    Some(match sym {
        0xFFE1 => Modifier::ShiftLeft,
        0xFFE2 => Modifier::ShiftRight,
        0xFFE3 => Modifier::ControlLeft,
        0xFFE4 => Modifier::ControlRight,
        0xFFE9 => Modifier::AltLeft,
        0xFFEA => Modifier::AltRight,
        0xFFEB => Modifier::SuperLeft,
        0xFFEC => Modifier::SuperRight,
        0xFE03 => Modifier::AltGraph,
        _ => return None,
    })
}

#[doc(hidden)] pub fn keysym_to_char(sym: u32) -> Option<char> {
    match sym {
        0x0020..=0x007E | 0x00A0..=0x00FF => char::from_u32(sym),
        0x0100_0100..=0x0110_FFFF => char::from_u32(sym & 0x00FF_FFFF),
        0xFFAA => Some('*'),
        0xFFAB => Some('+'),
        0xFFAD => Some('-'),
        0xFFAE => Some('.'),
        0xFFAF => Some('/'),
        0xFFB0..=0xFFB9 => char::from_u32(u32::from(b'0') + (sym - 0xFFB0)),
        _ => None,
    }
}

/// Translates one X11 `KeyPress` / `KeyRelease` event into a [`TranslatedX11Key`], updating
/// `held_mod_sides` to track simultaneous left/right modifier keys.
#[doc(hidden)] pub fn translate_x11_key(
    x11_keycode: u8,
    effective_keysym: Option<u32>,
    base_keysym: Option<u32>,
    mask_bits: u16,
    pressed: bool,
    held_mod_sides: &mut u8,
) -> TranslatedX11Key {
    let physical = x11_keycode_to_physical(x11_keycode);
    let logical_modifier = effective_keysym.and_then(modifier_x11_keysym);
    let post_mask =
        post_transition_x11_mask(mask_bits, physical, logical_modifier, pressed, held_mod_sides);
    let (mods, modifier_state) = decode_x11_modifiers(post_mask);

    if let Some(sym) = effective_keysym
        && let Some(named) = named_x11_keysym(sym)
    {
        return TranslatedX11Key {
            physical,
            logical: Some(KeyEvent { key: named, mods }),
            text: None,
            consumed_mods: Mods::default(),
            logical_modifier,
            mods,
            modifier_state,
        };
    }

    if let Some(sym) = effective_keysym
        && let Some(ch) = keysym_to_char(sym)
    {
        let unmod_ch = base_keysym.and_then(keysym_to_char);
        let unmod_str = unmod_ch.map(|c| c.to_string());
        if mods.cmd && ch != ' ' {
            let cmd_char = unmod_ch
                .filter(|c| c.is_ascii())
                .or_else(|| physical.and_then(crate::shortcuts::us_char))
                .unwrap_or(ch)
                .to_ascii_lowercase();
            let text = pressed.then(|| ch.to_string());
            return TranslatedX11Key {
                physical,
                logical: Some(KeyEvent {
                    key: Key::Command(cmd_char),
                    mods,
                }),
                text,
                consumed_mods: Mods::default(),
                logical_modifier,
                mods,
                modifier_state,
            };
        }
        let s = ch.to_string();
        let text = pressed.then(|| s.clone());
        let consumed_mods =
            crate::window::consumed_from(false, mods, text.as_deref(), unmod_str.as_deref());
        return TranslatedX11Key {
            physical,
            logical: Some(KeyEvent {
                key: Key::Text(s),
                mods,
            }),
            text,
            consumed_mods,
            logical_modifier,
            mods,
            modifier_state,
        };
    }

    // Fallback when no keysym mapping is available: map essential navigation / Escape / Enter
    // keys directly from the evdev physical code.
    let fallback_key = match physical {
        Some(PhysicalKeyCode::Escape) => Some(Key::Escape),
        Some(PhysicalKeyCode::Enter | PhysicalKeyCode::NumpadEnter) => Some(Key::Enter),
        Some(PhysicalKeyCode::Tab) => Some(Key::Tab),
        Some(PhysicalKeyCode::Backspace) => Some(Key::Backspace),
        Some(PhysicalKeyCode::Delete) => Some(Key::Delete),
        Some(PhysicalKeyCode::ArrowUp) => Some(Key::Up),
        Some(PhysicalKeyCode::ArrowDown) => Some(Key::Down),
        Some(PhysicalKeyCode::ArrowLeft) => Some(Key::Left),
        Some(PhysicalKeyCode::ArrowRight) => Some(Key::Right),
        Some(PhysicalKeyCode::Home) => Some(Key::Home),
        Some(PhysicalKeyCode::End) => Some(Key::End),
        Some(PhysicalKeyCode::PageUp) => Some(Key::PageUp),
        Some(PhysicalKeyCode::PageDown) => Some(Key::PageDown),
        Some(PhysicalKeyCode::Space) => Some(Key::Text(" ".to_owned())),
        _ => None,
    };
    let text = (pressed && physical == Some(PhysicalKeyCode::Space)).then(|| " ".to_owned());
    TranslatedX11Key {
        physical,
        logical: fallback_key.map(|key| KeyEvent { key, mods }),
        text,
        consumed_mods: Mods::default(),
        logical_modifier,
        mods,
        modifier_state,
    }
}

/// Returns `true` when an X11 `FocusOut` event on the parent window represents real window
/// deactivation (focus moved to another top-level app/window) rather than an internal grab or
/// pointer-focus artifact.
#[doc(hidden)] pub const fn should_dismiss_on_x11_focus_out(mode: u8, detail: u8) -> bool {
    let real_mode = mode == X11_NOTIFY_MODE_NORMAL || mode == X11_NOTIFY_MODE_WHILE_GRABBED;
    let ignored_detail = detail == X11_NOTIFY_DETAIL_INFERIOR
        || detail == X11_NOTIFY_DETAIL_POINTER
        || detail == X11_NOTIFY_DETAIL_POINTER_ROOT
        || detail == X11_NOTIFY_DETAIL_NONE;
    real_mode && !ignored_detail
}
