//! USB HID keyboard and keypad usage codes reported by UIKit.

use crate::{Key, PhysicalKeyCode};

pub(crate) const HID_KEYBOARD_A: isize = 0x04;
pub(crate) const HID_KEYBOARD_Z: isize = 0x1D;
pub(crate) const HID_KEYBOARD_1: isize = 0x1E;
pub(crate) const HID_KEYBOARD_9: isize = 0x26;
pub(crate) const HID_KEYBOARD_0: isize = 0x27;
pub(crate) const HID_KEYBOARD_RETURN_OR_ENTER: isize = 0x28;
pub(crate) const HID_KEYBOARD_ESCAPE: isize = 0x29;
pub(crate) const HID_KEYBOARD_DELETE_OR_BACKSPACE: isize = 0x2A;
pub(crate) const HID_KEYBOARD_TAB: isize = 0x2B;
pub(crate) const HID_KEYBOARD_SPACEBAR: isize = 0x2C;
pub(crate) const HID_KEYBOARD_HYPHEN: isize = 0x2D;
pub(crate) const HID_KEYBOARD_EQUAL_SIGN: isize = 0x2E;
pub(crate) const HID_KEYBOARD_OPEN_BRACKET: isize = 0x2F;
pub(crate) const HID_KEYBOARD_CLOSE_BRACKET: isize = 0x30;
pub(crate) const HID_KEYBOARD_BACKSLASH: isize = 0x31;
pub(crate) const HID_KEYBOARD_NON_US_POUND: isize = 0x32;
pub(crate) const HID_KEYBOARD_SEMICOLON: isize = 0x33;
pub(crate) const HID_KEYBOARD_QUOTE: isize = 0x34;
pub(crate) const HID_KEYBOARD_GRAVE_ACCENT: isize = 0x35;
pub(crate) const HID_KEYBOARD_COMMA: isize = 0x36;
pub(crate) const HID_KEYBOARD_PERIOD: isize = 0x37;
pub(crate) const HID_KEYBOARD_SLASH: isize = 0x38;
pub(crate) const HID_KEYBOARD_CAPS_LOCK: isize = 0x39;
pub(crate) const HID_KEYBOARD_F1: isize = 0x3A;
pub(crate) const HID_KEYBOARD_F12: isize = 0x45;
pub(crate) const HID_KEYBOARD_PRINT_SCREEN: isize = 0x46;
pub(crate) const HID_KEYBOARD_SCROLL_LOCK: isize = 0x47;
pub(crate) const HID_KEYBOARD_PAUSE: isize = 0x48;
pub(crate) const HID_KEYBOARD_INSERT: isize = 0x49;
pub(crate) const HID_KEYBOARD_HOME: isize = 0x4A;
pub(crate) const HID_KEYBOARD_PAGE_UP: isize = 0x4B;
pub(crate) const HID_KEYBOARD_DELETE_FORWARD: isize = 0x4C;
pub(crate) const HID_KEYBOARD_END: isize = 0x4D;
pub(crate) const HID_KEYBOARD_PAGE_DOWN: isize = 0x4E;
pub(crate) const HID_KEYBOARD_RIGHT_ARROW: isize = 0x4F;
pub(crate) const HID_KEYBOARD_LEFT_ARROW: isize = 0x50;
pub(crate) const HID_KEYBOARD_DOWN_ARROW: isize = 0x51;
pub(crate) const HID_KEYBOARD_UP_ARROW: isize = 0x52;
pub(crate) const HID_KEYPAD_NUM_LOCK: isize = 0x53;
pub(crate) const HID_KEYPAD_SLASH: isize = 0x54;
pub(crate) const HID_KEYPAD_ASTERISK: isize = 0x55;
pub(crate) const HID_KEYPAD_HYPHEN: isize = 0x56;
pub(crate) const HID_KEYPAD_PLUS: isize = 0x57;
pub(crate) const HID_KEYPAD_ENTER: isize = 0x58;
pub(crate) const HID_KEYPAD_1: isize = 0x59;
pub(crate) const HID_KEYPAD_9: isize = 0x61;
pub(crate) const HID_KEYPAD_0: isize = 0x62;
pub(crate) const HID_KEYPAD_PERIOD: isize = 0x63;
pub(crate) const HID_KEYBOARD_NON_US_BACKSLASH: isize = 0x64;
pub(crate) const HID_KEYBOARD_APPLICATION: isize = 0x65;
pub(crate) const HID_KEYPAD_EQUAL_SIGN: isize = 0x67;
pub(crate) const HID_KEYBOARD_F13: isize = 0x68;
pub(crate) const HID_KEYBOARD_F24: isize = 0x73;
pub(crate) const HID_KEYPAD_COMMA: isize = 0x85;
pub(crate) const HID_KEYBOARD_INTL_1: isize = 0x87;
pub(crate) const HID_KEYBOARD_INTL_2: isize = 0x88;
pub(crate) const HID_KEYBOARD_INTL_3: isize = 0x89;
pub(crate) const HID_KEYBOARD_INTL_4: isize = 0x8A;
pub(crate) const HID_KEYBOARD_INTL_5: isize = 0x8B;
pub(crate) const HID_KEYBOARD_LANG_1: isize = 0x90;
pub(crate) const HID_KEYBOARD_LANG_2: isize = 0x91;
pub(crate) const HID_KEYBOARD_LEFT_CONTROL: isize = 0xE0;
pub(crate) const HID_KEYBOARD_LEFT_SHIFT: isize = 0xE1;
pub(crate) const HID_KEYBOARD_LEFT_ALT: isize = 0xE2;
pub(crate) const HID_KEYBOARD_LEFT_GUI: isize = 0xE3;
pub(crate) const HID_KEYBOARD_RIGHT_CONTROL: isize = 0xE4;
pub(crate) const HID_KEYBOARD_RIGHT_SHIFT: isize = 0xE5;
pub(crate) const HID_KEYBOARD_RIGHT_ALT: isize = 0xE6;
pub(crate) const HID_KEYBOARD_RIGHT_GUI: isize = 0xE7;

/// Whether `usage` is one of the 8 standalone USB HID modifier keys (`Left/Right` Ctrl, Shift,
/// Alt/Option, GUI/Command).
#[inline]
pub(crate) const fn is_modifier_hid(usage: isize) -> bool {
    usage >= HID_KEYBOARD_LEFT_CONTROL && usage <= HID_KEYBOARD_RIGHT_GUI
}

/// Maps a USB HID Keyboard/Keypad Page (0x07) usage ID (`UIKeyboardHIDUsage`) to Rune's
/// [`PhysicalKeyCode`].
pub(crate) const fn physical_key_from_hid(usage: isize) -> Option<PhysicalKeyCode> {
    use PhysicalKeyCode as Code;
    const LETTERS: [Code; 26] = [
        Code::KeyA, Code::KeyB, Code::KeyC, Code::KeyD, Code::KeyE, Code::KeyF, Code::KeyG,
        Code::KeyH, Code::KeyI, Code::KeyJ, Code::KeyK, Code::KeyL, Code::KeyM, Code::KeyN,
        Code::KeyO, Code::KeyP, Code::KeyQ, Code::KeyR, Code::KeyS, Code::KeyT, Code::KeyU,
        Code::KeyV, Code::KeyW, Code::KeyX, Code::KeyY, Code::KeyZ,
    ];
    const DIGITS_1_TO_9: [Code; 9] = [
        Code::Digit1, Code::Digit2, Code::Digit3, Code::Digit4, Code::Digit5,
        Code::Digit6, Code::Digit7, Code::Digit8, Code::Digit9,
    ];
    const F1_TO_F12: [Code; 12] = [
        Code::F1, Code::F2, Code::F3, Code::F4, Code::F5, Code::F6,
        Code::F7, Code::F8, Code::F9, Code::F10, Code::F11, Code::F12,
    ];
    const F13_TO_F24: [Code; 12] = [
        Code::F13, Code::F14, Code::F15, Code::F16, Code::F17, Code::F18,
        Code::F19, Code::F20, Code::F21, Code::F22, Code::F23, Code::F24,
    ];
    const NUMPAD_1_TO_9: [Code; 9] = [
        Code::Numpad1, Code::Numpad2, Code::Numpad3, Code::Numpad4, Code::Numpad5,
        Code::Numpad6, Code::Numpad7, Code::Numpad8, Code::Numpad9,
    ];

    if usage >= HID_KEYBOARD_A && usage <= HID_KEYBOARD_Z {
        return Some(LETTERS[(usage - HID_KEYBOARD_A) as usize]);
    }
    if usage >= HID_KEYBOARD_1 && usage <= HID_KEYBOARD_9 {
        return Some(DIGITS_1_TO_9[(usage - HID_KEYBOARD_1) as usize]);
    }
    if usage >= HID_KEYBOARD_F1 && usage <= HID_KEYBOARD_F12 {
        return Some(F1_TO_F12[(usage - HID_KEYBOARD_F1) as usize]);
    }
    if usage >= HID_KEYBOARD_F13 && usage <= HID_KEYBOARD_F24 {
        return Some(F13_TO_F24[(usage - HID_KEYBOARD_F13) as usize]);
    }
    if usage >= HID_KEYPAD_1 && usage <= HID_KEYPAD_9 {
        return Some(NUMPAD_1_TO_9[(usage - HID_KEYPAD_1) as usize]);
    }

    Some(match usage {
        HID_KEYBOARD_0 => Code::Digit0,
        HID_KEYBOARD_RETURN_OR_ENTER => Code::Enter,
        HID_KEYBOARD_ESCAPE => Code::Escape,
        HID_KEYBOARD_DELETE_OR_BACKSPACE => Code::Backspace,
        HID_KEYBOARD_TAB => Code::Tab,
        HID_KEYBOARD_SPACEBAR => Code::Space,
        HID_KEYBOARD_HYPHEN => Code::Minus,
        HID_KEYBOARD_EQUAL_SIGN => Code::Equal,
        HID_KEYBOARD_OPEN_BRACKET => Code::BracketLeft,
        HID_KEYBOARD_CLOSE_BRACKET => Code::BracketRight,
        HID_KEYBOARD_BACKSLASH | HID_KEYBOARD_NON_US_POUND => Code::Backslash,
        HID_KEYBOARD_SEMICOLON => Code::Semicolon,
        HID_KEYBOARD_QUOTE => Code::Quote,
        HID_KEYBOARD_GRAVE_ACCENT => Code::Backquote,
        HID_KEYBOARD_COMMA => Code::Comma,
        HID_KEYBOARD_PERIOD => Code::Period,
        HID_KEYBOARD_SLASH => Code::Slash,
        HID_KEYBOARD_CAPS_LOCK => Code::CapsLock,
        HID_KEYBOARD_PRINT_SCREEN => Code::PrintScreen,
        HID_KEYBOARD_SCROLL_LOCK => Code::ScrollLock,
        HID_KEYBOARD_PAUSE => Code::Pause,
        HID_KEYBOARD_INSERT => Code::Insert,
        HID_KEYBOARD_HOME => Code::Home,
        HID_KEYBOARD_PAGE_UP => Code::PageUp,
        HID_KEYBOARD_DELETE_FORWARD => Code::Delete,
        HID_KEYBOARD_END => Code::End,
        HID_KEYBOARD_PAGE_DOWN => Code::PageDown,
        HID_KEYBOARD_RIGHT_ARROW => Code::ArrowRight,
        HID_KEYBOARD_LEFT_ARROW => Code::ArrowLeft,
        HID_KEYBOARD_DOWN_ARROW => Code::ArrowDown,
        HID_KEYBOARD_UP_ARROW => Code::ArrowUp,
        HID_KEYPAD_NUM_LOCK => Code::NumLock,
        HID_KEYPAD_SLASH => Code::NumpadDivide,
        HID_KEYPAD_ASTERISK => Code::NumpadMultiply,
        HID_KEYPAD_HYPHEN => Code::NumpadSubtract,
        HID_KEYPAD_PLUS => Code::NumpadAdd,
        HID_KEYPAD_ENTER => Code::NumpadEnter,
        HID_KEYPAD_0 => Code::Numpad0,
        HID_KEYPAD_PERIOD => Code::NumpadDecimal,
        HID_KEYBOARD_NON_US_BACKSLASH => Code::IntlBackslash,
        HID_KEYBOARD_APPLICATION => Code::ContextMenu,
        HID_KEYPAD_EQUAL_SIGN => Code::NumpadEqual,
        HID_KEYPAD_COMMA => Code::NumpadComma,
        HID_KEYBOARD_INTL_1 => Code::IntlRo,
        HID_KEYBOARD_INTL_2 => Code::KanaMode,
        HID_KEYBOARD_INTL_3 => Code::IntlYen,
        HID_KEYBOARD_INTL_4 => Code::Convert,
        HID_KEYBOARD_INTL_5 => Code::NonConvert,
        HID_KEYBOARD_LANG_1 => Code::Lang1,
        HID_KEYBOARD_LANG_2 => Code::Lang2,
        HID_KEYBOARD_LEFT_CONTROL => Code::ControlLeft,
        HID_KEYBOARD_LEFT_SHIFT => Code::ShiftLeft,
        HID_KEYBOARD_LEFT_ALT => Code::AltLeft,
        HID_KEYBOARD_LEFT_GUI => Code::SuperLeft,
        HID_KEYBOARD_RIGHT_CONTROL => Code::ControlRight,
        HID_KEYBOARD_RIGHT_SHIFT => Code::ShiftRight,
        HID_KEYBOARD_RIGHT_ALT => Code::AltRight,
        HID_KEYBOARD_RIGHT_GUI => Code::SuperRight,
        _ => return None,
    })
}

/// Maps a non-character USB HID usage ID to a named Rune [`Key`].
pub(super) fn named_key_from_hid(usage: isize) -> Option<Key> {
    if (HID_KEYBOARD_F1..=HID_KEYBOARD_F12).contains(&usage) {
        return Some(Key::Function((usage - HID_KEYBOARD_F1 + 1) as u8));
    }
    if (HID_KEYBOARD_F13..=HID_KEYBOARD_F24).contains(&usage) {
        return Some(Key::Function((usage - HID_KEYBOARD_F13 + 13) as u8));
    }
    Some(match usage {
        HID_KEYBOARD_RETURN_OR_ENTER | HID_KEYPAD_ENTER => Key::Enter,
        HID_KEYBOARD_ESCAPE => Key::Escape,
        HID_KEYBOARD_DELETE_OR_BACKSPACE => Key::Backspace,
        HID_KEYBOARD_TAB => Key::Tab,
        HID_KEYBOARD_CAPS_LOCK => Key::CapsLock,
        HID_KEYBOARD_PRINT_SCREEN => Key::PrintScreen,
        HID_KEYBOARD_SCROLL_LOCK => Key::ScrollLock,
        HID_KEYBOARD_PAUSE => Key::Pause,
        HID_KEYBOARD_INSERT => Key::Insert,
        HID_KEYBOARD_HOME => Key::Home,
        HID_KEYBOARD_PAGE_UP => Key::PageUp,
        HID_KEYBOARD_DELETE_FORWARD => Key::Delete,
        HID_KEYBOARD_END => Key::End,
        HID_KEYBOARD_PAGE_DOWN => Key::PageDown,
        HID_KEYBOARD_RIGHT_ARROW => Key::Right,
        HID_KEYBOARD_LEFT_ARROW => Key::Left,
        HID_KEYBOARD_DOWN_ARROW => Key::Down,
        HID_KEYBOARD_UP_ARROW => Key::Up,
        HID_KEYPAD_NUM_LOCK => Key::NumLock,
        HID_KEYBOARD_APPLICATION => Key::ContextMenu,
        _ => return None,
    })
}

/// Printable character fallback for numeric keypad HID usages.
pub(super) const fn numpad_char_from_hid(usage: isize) -> Option<char> {
    if usage >= HID_KEYPAD_1 && usage <= HID_KEYPAD_9 {
        return Some((b'1' + (usage - HID_KEYPAD_1) as u8) as char);
    }
    Some(match usage {
        HID_KEYPAD_0 => '0',
        HID_KEYPAD_SLASH => '/',
        HID_KEYPAD_ASTERISK => '*',
        HID_KEYPAD_HYPHEN => '-',
        HID_KEYPAD_PLUS => '+',
        HID_KEYPAD_PERIOD => '.',
        HID_KEYPAD_EQUAL_SIGN => '=',
        HID_KEYPAD_COMMA => ',',
        _ => return None,
    })
}
