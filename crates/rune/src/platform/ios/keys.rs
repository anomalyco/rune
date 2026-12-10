//! Pure UIKit hardware keyboard translation (`UIKey` -> Rune `PhysicalKeyCode`, `Key`, `Mods`)
//! and held-key auto-repeat state machine for iOS (`RuneView`).
//!
//! Compiled on every test target so USB HID usage mapping, `UIKeyInput*` fallbacks, Apple `⌘`
//! shortcut routing, modifier state, and key-repeat timing/cancellation are verified off-device.

use crate::machine::{Attempt, Effects, Seq};
use crate::{Key, KeyEvent, KeyModifierState, Mods, PhysicalKeyCode};

// ── UIKit `UIKeyModifierFlags` bitmask ──────────────────────────────────────────────────────────

/// `UIKeyModifierAlphaShift` (Caps Lock, `1 << 16`).
pub(crate) const UI_KEY_MODIFIER_ALPHA_SHIFT: isize = 1 << 16;
/// `UIKeyModifierShift` (`1 << 17`).
pub(crate) const UI_KEY_MODIFIER_SHIFT: isize = 1 << 17;
/// `UIKeyModifierControl` (`1 << 18`).
pub(crate) const UI_KEY_MODIFIER_CONTROL: isize = 1 << 18;
/// `UIKeyModifierAlternate` (Option / Alt, `1 << 19`).
pub(crate) const UI_KEY_MODIFIER_ALTERNATE: isize = 1 << 19;
/// `UIKeyModifierCommand` (`⌘`, `1 << 20`).
pub(crate) const UI_KEY_MODIFIER_COMMAND: isize = 1 << 20;
/// `UIKeyModifierNumericPad` (`1 << 21`).
#[cfg(test)]
pub(crate) const UI_KEY_MODIFIER_NUMERIC_PAD: isize = 1 << 21;

// ── UIKit `UIKeyboardHIDUsage` (USB HID Usage Page 0x07: Keyboard/Keypad) ──────────────────────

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

// ── UIKit `UIPressType` (`NSInteger`, iOS 9.0+ / tvOS 9.0+) ───────────────────────────────────

pub(crate) const UI_PRESS_TYPE_UP_ARROW: isize = 0;
pub(crate) const UI_PRESS_TYPE_DOWN_ARROW: isize = 1;
pub(crate) const UI_PRESS_TYPE_LEFT_ARROW: isize = 2;
pub(crate) const UI_PRESS_TYPE_RIGHT_ARROW: isize = 3;
pub(crate) const UI_PRESS_TYPE_SELECT: isize = 4;
pub(crate) const UI_PRESS_TYPE_MENU: isize = 5;
#[cfg(test)]
pub(crate) const UI_PRESS_TYPE_PLAY_PAUSE: isize = 6;
pub(crate) const UI_PRESS_TYPE_PAGE_UP: isize = 30;
pub(crate) const UI_PRESS_TYPE_PAGE_DOWN: isize = 31;

/// Maps a UIKit `UIPress.type` (`UIPressType`) into a synthetic [`RawUiKey`] when
/// `UIPress.key` is `nil` (for example remote controls, Siri Remote directional/select/menu
/// presses, or game-controller D-pads).
///
/// Leaves `PlayPause` and unrecognized/system press types as `None` so UIKit retains default
/// media and hardware-button routing.
pub(crate) fn raw_ui_key_from_press_type(press_type: isize) -> Option<RawUiKey> {
    let hid_usage = match press_type {
        UI_PRESS_TYPE_UP_ARROW => HID_KEYBOARD_UP_ARROW,
        UI_PRESS_TYPE_DOWN_ARROW => HID_KEYBOARD_DOWN_ARROW,
        UI_PRESS_TYPE_LEFT_ARROW => HID_KEYBOARD_LEFT_ARROW,
        UI_PRESS_TYPE_RIGHT_ARROW => HID_KEYBOARD_RIGHT_ARROW,
        UI_PRESS_TYPE_SELECT => HID_KEYBOARD_RETURN_OR_ENTER,
        UI_PRESS_TYPE_MENU => HID_KEYBOARD_ESCAPE,
        UI_PRESS_TYPE_PAGE_UP => HID_KEYBOARD_PAGE_UP,
        UI_PRESS_TYPE_PAGE_DOWN => HID_KEYBOARD_PAGE_DOWN,
        _ => return None,
    };
    Some(RawUiKey {
        hid_usage,
        modifier_flags: 0,
        characters: String::new(),
        characters_ignoring_modifiers: String::new(),
    })
}

/// Standard iPadOS/macOS initial delay before a held hardware key begins repeating (400 ms).
pub(crate) const KEY_REPEAT_DELAY_SECS: f64 = 0.4;
/// Standard iPadOS/macOS repeat interval while a hardware key remains held (50 ms, 20 keys/s).
pub(crate) const KEY_REPEAT_INTERVAL_SECS: f64 = 0.05;

/// Maximum simultaneously held hardware keys tracked per `RuneView`.
const MAX_HELD_KEYS: usize = 16;

/// Pure snapshot of a UIKit `UIKey` passed from `pressesBegan`/`Changed`/`Ended`/`Cancelled`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RawUiKey {
    /// `UIKey.keyCode` (`UIKeyboardHIDUsage`, USB HID Keyboard/Keypad Page 0x07).
    pub(crate) hid_usage: isize,
    /// `UIKey.modifierFlags` (`UIKeyModifierFlags` bitmask).
    pub(crate) modifier_flags: isize,
    /// `UIKey.characters` (characters produced with modifiers applied).
    pub(crate) characters: String,
    /// `UIKey.charactersIgnoringModifiers` (characters produced without modifiers).
    pub(crate) characters_ignoring_modifiers: String,
}

/// Translated Rune hardware key input derived from one [`RawUiKey`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MappedKey {
    pub(crate) physical: Option<PhysicalKeyCode>,
    pub(crate) logical: Option<KeyEvent>,
    pub(crate) base: Option<char>,
    pub(crate) mods: Mods,
    pub(crate) modifier_state: KeyModifierState,
    pub(crate) text: Option<String>,
    pub(crate) consumed_mods: Mods,
    /// Whether holding this key should trigger auto-repeat on iOS.
    pub(crate) repeats: bool,
    /// Whether this press represents a standalone modifier key (`0xE0..=0xE7`).
    pub(crate) is_modifier: bool,
}

impl MappedKey {
    /// Whether two mapped keys refer to the same physical or logical key (for matching `KeyUp`
    /// against a held repeating key).
    pub(crate) fn same_key(&self, other: &Self) -> bool {
        match (self.physical, other.physical) {
            (Some(a), Some(b)) => a == b,
            _ => self.logical.as_ref().map(|e| &e.key) == other.logical.as_ref().map(|e| &e.key),
        }
    }
}

/// Maps UIKit `UIKeyModifierFlags` to Rune [`Mods`].
///
/// iOS hardware keyboards follow macOS conventions: `⌘` (`UIKeyModifierCommand`) is the primary
/// shortcut modifier (`cmd = logo`), regardless of which host OS runs unit tests.
#[inline]
pub(crate) const fn map_mods(flags: isize) -> Mods {
    let shift = (flags & UI_KEY_MODIFIER_SHIFT) != 0;
    let ctrl = (flags & UI_KEY_MODIFIER_CONTROL) != 0;
    let alt = (flags & UI_KEY_MODIFIER_ALTERNATE) != 0;
    let logo = (flags & UI_KEY_MODIFIER_COMMAND) != 0;
    Mods {
        shift,
        cmd: logo,
        alt,
        ctrl,
        logo,
    }
}

/// Extracts lock-key state (`CapsLock` from `UIKeyModifierAlphaShift`) into [`KeyModifierState`].
#[inline]
pub(crate) fn map_key_modifier_state(flags: isize) -> KeyModifierState {
    KeyModifierState::default().with_caps_lock((flags & UI_KEY_MODIFIER_ALPHA_SHIFT) != 0)
}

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
fn named_key_from_hid(usage: isize) -> Option<Key> {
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

/// Fallback mapping for UIKit's `UIKeyInput*` sentinel strings when `hid_usage` is unknown (`0`).
fn named_key_from_uikit_string(s: &str) -> Option<Key> {
    Some(match s {
        "UIKeyInputUpArrow" => Key::Up,
        "UIKeyInputDownArrow" => Key::Down,
        "UIKeyInputLeftArrow" => Key::Left,
        "UIKeyInputRightArrow" => Key::Right,
        "UIKeyInputEscape" => Key::Escape,
        "UIKeyInputPageUp" => Key::PageUp,
        "UIKeyInputPageDown" => Key::PageDown,
        "UIKeyInputHome" => Key::Home,
        "UIKeyInputEnd" => Key::End,
        "UIKeyInputDelete" => Key::Delete,
        "UIKeyInputF1" => Key::Function(1),
        "UIKeyInputF2" => Key::Function(2),
        "UIKeyInputF3" => Key::Function(3),
        "UIKeyInputF4" => Key::Function(4),
        "UIKeyInputF5" => Key::Function(5),
        "UIKeyInputF6" => Key::Function(6),
        "UIKeyInputF7" => Key::Function(7),
        "UIKeyInputF8" => Key::Function(8),
        "UIKeyInputF9" => Key::Function(9),
        "UIKeyInputF10" => Key::Function(10),
        "UIKeyInputF11" => Key::Function(11),
        "UIKeyInputF12" => Key::Function(12),
        _ => return None,
    })
}

/// Printable character fallback for numeric keypad HID usages.
const fn numpad_char_from_hid(usage: isize) -> Option<char> {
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

/// Whether `s` is a UIKit `UIKeyInput*` sentinel string rather than literal typed text.
fn is_uikit_sentinel(s: &str) -> bool {
    s.starts_with("UIKeyInput")
}

/// Non-empty printable text (no ASCII/Unicode control characters and not a `UIKeyInput*` sentinel).
fn printable_str(s: &str) -> Option<&str> {
    if s.is_empty() || is_uikit_sentinel(s) {
        return None;
    }
    let has_control = if s.is_ascii() {
        s.bytes().any(|b| b.is_ascii_control())
    } else {
        s.chars().any(char::is_control)
    };
    (!has_control).then_some(s)
}

/// Extracts a single character from an already-validated printable string.
fn single_char(s: &str) -> Option<char> {
    let mut chars = s.chars();
    chars.next().filter(|_| chars.next().is_none())
}

/// Whether a non-modifier logical key repeats when held down on an iOS hardware keyboard.
fn key_repeats(key: Option<&Key>) -> bool {
    !matches!(
        key,
        Some(
            Key::CapsLock
                | Key::NumLock
                | Key::ScrollLock
                | Key::PrintScreen
                | Key::Pause
                | Key::ContextMenu
        )
    )
}

/// Translates a UIKit `UIKey` snapshot into Rune's physical key, logical [`KeyEvent`],
/// unmodified base character, text, consumed modifiers, and repeat eligibility.
///
/// Returns `None` only when `raw` carries neither a recognized HID usage nor a usable key/text.
pub(crate) fn map_ui_key(raw: &RawUiKey, pressed: bool) -> Option<MappedKey> {
    let mods = map_mods(raw.modifier_flags);
    let modifier_state = map_key_modifier_state(raw.modifier_flags);
    let physical = physical_key_from_hid(raw.hid_usage);

    // 1. Standalone modifier key (`Left/Right` Shift, Control, Option, Command).
    if is_modifier_hid(raw.hid_usage) {
        return Some(MappedKey {
            physical,
            logical: None,
            base: None,
            mods,
            modifier_state,
            text: None,
            consumed_mods: Mods::default(),
            repeats: false,
            is_modifier: true,
        });
    }

    // 2. Named non-character keys (arrows, Escape, Tab, Return, Backspace, Delete, Home/End,
    //    PageUp/PageDown, Function keys, locks, etc.).
    if let Some(named) = named_key_from_hid(raw.hid_usage)
        .or_else(|| named_key_from_uikit_string(&raw.characters))
        .or_else(|| named_key_from_uikit_string(&raw.characters_ignoring_modifiers))
    {
        let text = if pressed {
            match named {
                Key::Enter => Some("\r".to_owned()),
                Key::Tab => Some("\t".to_owned()),
                _ => None,
            }
        } else {
            None
        };
        let repeats = key_repeats(Some(&named));
        return Some(MappedKey {
            physical,
            logical: Some(KeyEvent { key: named, mods }),
            base: None,
            mods,
            modifier_state,
            text,
            consumed_mods: Mods::default(),
            repeats,
            is_modifier: false,
        });
    }

    // 3. Spacebar: `Key::Text(" ")` (including `⌘Space`, matching macOS), or layout-composed text
    //    such as Option+Space -> NBSP (`"\u{00a0}"`).
    if raw.hid_usage == HID_KEYBOARD_SPACEBAR {
        let typed = if mods.cmd || mods.ctrl {
            " ".to_owned()
        } else {
            printable_str(&raw.characters).unwrap_or(" ").to_owned()
        };
        let text = pressed.then(|| typed.clone());
        let consumed_mods = crate::window::consumed_from(false, mods, text.as_deref(), Some(" "));
        return Some(MappedKey {
            physical,
            logical: Some(KeyEvent { key: Key::Text(typed), mods }),
            base: Some(' '),
            mods,
            modifier_state,
            text,
            consumed_mods,
            repeats: true,
            is_modifier: false,
        });
    }

    // 4. Character / Command keys (letters, digits, punctuation, numpad).
    let us_fallback = physical
        .and_then(crate::shortcuts::us_char)
        .or_else(|| numpad_char_from_hid(raw.hid_usage));
    let chars_printable = printable_str(&raw.characters);
    let base_printable = printable_str(&raw.characters_ignoring_modifiers);
    let raw_base = base_printable
        .and_then(single_char)
        .map(|c| if c.is_alphabetic() { crate::input::chord::lower(c) } else { c });
    let base = raw_base.or(us_fallback);

    let (logical, text) = if mods.cmd {
        // `⌘` shortcut routed like macOS: emit `Key::Command(c)` (Space stays `Key::Text(" ")`).
        let ch = raw_base
            .or_else(|| chars_printable.and_then(single_char).map(crate::input::chord::lower))
            .or(us_fallback);
        let Some(c) = ch else {
            return physical.map(|code| MappedKey {
                physical: Some(code),
                logical: None,
                base,
                mods,
                modifier_state,
                text: None,
                consumed_mods: Mods::default(),
                repeats: false,
                is_modifier: false,
            });
        };
        if c == ' ' {
            let t = pressed.then(|| " ".to_owned());
            (Some(KeyEvent { key: Key::Text(" ".to_owned()), mods }), t)
        } else {
            // Non-ASCII layouts (Cyrillic, Greek, Arabic, Hebrew) fall back to the US physical
            // character for `Key::Command` so ⌘A/⌘C/⌘V/⌘Z work across layouts while `base` still
            // preserves the layout's native character for `Tx::key_base()`.
            let cmd_char = if c.is_ascii() {
                c.to_ascii_lowercase()
            } else {
                us_fallback.unwrap_or_else(|| crate::input::chord::lower(c))
            };
            let t = pressed.then(|| base_printable.map(str::to_owned).unwrap_or_else(|| cmd_char.to_string()));
            (Some(KeyEvent { key: Key::Command(cmd_char), mods }), t)
        }
    } else if mods.ctrl {
        // Control chords often report ASCII control bytes (`\x01`..`\x1f`) in `characters`.
        // Prefer the unmodified character so macOS/iOS Emacs bindings (`Ctrl+A/E/K`) and
        // `Chord::parse("ctrl+...")` match cleanly without inserting text.
        let s = chars_printable
            .or(base_printable)
            .map(str::to_owned)
            .or_else(|| us_fallback.map(|c| c.to_string()));
        let text = if pressed { s.clone() } else { None };
        let logical = s.map(|text| KeyEvent { key: Key::Text(text), mods });
        (logical, text)
    } else if let Some(typed) = chars_printable {
        let owned = typed.to_owned();
        let text = pressed.then(|| owned.clone());
        (Some(KeyEvent { key: Key::Text(owned), mods }), text)
    } else if !mods.alt {
        // Synthetic or control-only events without Option/Alt fall back to unmodified/US text.
        let s = base_printable
            .map(str::to_owned)
            .or_else(|| us_fallback.map(|c| c.to_string()));
        let text = if pressed { s.clone() } else { None };
        let logical = s.map(|text| KeyEvent { key: Key::Text(text), mods });
        (logical, text)
    } else {
        // Option dead key (empty `characters` while Option is held): deliver physical key only.
        (None, None)
    };

    if physical.is_none() && logical.is_none() {
        return None;
    }

    let consumed_mods = if mods.cmd {
        Mods::default()
    } else {
        let mut raw_base_buf = [0u8; 4];
        let unmodified = raw_base
            .map(|c| c.encode_utf8(&mut raw_base_buf) as &str)
            .or(base_printable);
        crate::window::consumed_from(false, mods, text.as_deref(), unmodified)
    };
    let repeats = logical.is_some();

    Some(MappedKey {
        physical,
        logical,
        base,
        mods,
        modifier_state,
        text,
        consumed_mods,
        repeats,
        is_modifier: false,
    })
}

// ── Key-repeat state machine & active held-key tracker ─────────────────────────────────────────

/// Explicit state machine for iOS hardware key auto-repeat.
///
/// UIKit's `pressesBegan:withEvent:` does not synthesize repeat events while a hardware key stays
/// held; this machine arms an initial delay (`KEY_REPEAT_DELAY_SECS`), then emits repeated presses
/// every `KEY_REPEAT_INTERVAL_SECS` fenced by a monotonic [`Attempt`] token so stale main-queue
/// timers after release, focus loss, or backgrounding are ignored.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum RepeatState {
    /// No hardware key is currently repeating.
    #[default]
    Idle,
    /// `key` is held and will repeat when `attempt` fires.
    Holding {
        key: MappedKey,
        attempt: Attempt,
    },
}

/// Input events for [`step_repeat`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RepeatEvent {
    /// A hardware key went down.
    Press(MappedKey),
    /// A hardware key went up or was cancelled.
    Release(MappedKey),
    /// Modifier flags changed while keys may be held (`pressesChanged:withEvent:`).
    ModifiersChanged(Mods),
    /// A scheduled repeat timer fired.
    Timer(Attempt),
    /// View backgrounded, detached, or destroyed; cancel any active repeat.
    Cancel,
}

/// Declarative effects produced by [`step_repeat`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RepeatEffect {
    /// Deliver a repeated key press to the runtime (`repeat: true`).
    EmitRepeat(MappedKey),
    /// Arm a one-shot timer on the main queue for `attempt` after `secs`.
    Schedule { attempt: Attempt, secs: f64 },
}

/// Advances the iOS hardware key-repeat state machine by one [`RepeatEvent`].
pub(crate) fn step_repeat(
    seq: &mut Seq,
    state: &mut RepeatState,
    event: RepeatEvent,
) -> Effects<RepeatEffect> {
    match event {
        RepeatEvent::Press(key) => {
            if !key.repeats {
                return Effects::none();
            }
            let attempt = seq.next();
            *state = RepeatState::Holding { key, attempt };
            Effects::one(RepeatEffect::Schedule {
                attempt,
                secs: KEY_REPEAT_DELAY_SECS,
            })
        }
        RepeatEvent::Release(released) => {
            if let RepeatState::Holding { key, .. } = state
                && (released.is_modifier || key.same_key(&released))
            {
                *state = RepeatState::Idle;
            }
            Effects::none()
        }
        RepeatEvent::ModifiersChanged(next_mods) => {
            if let RepeatState::Holding { key, .. } = state
                && key.mods != next_mods
            {
                *state = RepeatState::Idle;
            }
            Effects::none()
        }
        RepeatEvent::Timer(attempt) => {
            let RepeatState::Holding { key, attempt: armed } = state else {
                return Effects::none();
            };
            if *armed != attempt {
                return Effects::none();
            }
            let repeated = key.clone();
            let next_attempt = seq.next();
            *armed = next_attempt;
            Effects::two(
                RepeatEffect::EmitRepeat(repeated),
                RepeatEffect::Schedule {
                    attempt: next_attempt,
                    secs: KEY_REPEAT_INTERVAL_SECS,
                },
            )
        }
        RepeatEvent::Cancel => {
            *state = RepeatState::Idle;
            Effects::none()
        }
    }
}

/// Tracks active pressed hardware keys (by HID usage) so backgrounding, detaching, or destroying
/// a `RuneView` emits `KeysLost` only when hardware keys or modifiers are actually held.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HeldKeys {
    usages: Vec<isize>,
    had_mods: bool,
}

impl HeldKeys {
    pub(crate) fn press(&mut self, hid_usage: isize, mods: Mods) {
        if mods != Mods::default() {
            self.had_mods = true;
        }
        if hid_usage != 0 && !self.usages.contains(&hid_usage) && self.usages.len() < MAX_HELD_KEYS {
            self.usages.push(hid_usage);
        }
    }

    pub(crate) fn release(&mut self, hid_usage: isize, mods: Mods) {
        if let Some(pos) = self.usages.iter().position(|&u| u == hid_usage) {
            self.usages.swap_remove(pos);
        }
        self.had_mods = mods != Mods::default();
    }

    pub(crate) fn note_mods(&mut self, mods: Mods) {
        self.had_mods = mods != Mods::default();
    }

    /// Clears all tracked keys and returns `true` if any key or modifier was held.
    pub(crate) fn clear_any(&mut self) -> bool {
        let had = !self.usages.is_empty() || self.had_mods;
        self.usages.clear();
        self.had_mods = false;
        had
    }
}