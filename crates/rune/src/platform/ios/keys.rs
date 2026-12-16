//! Pure UIKit hardware keyboard translation (`UIKey` -> Rune `PhysicalKeyCode`, `Key`, `Mods`)
//! and held-key auto-repeat state machine for iOS (`RuneView`).
//!
//! Compiled on every test target so USB HID usage mapping, `UIKeyInput*` fallbacks, Apple `⌘`
//! shortcut routing, modifier state, and key-repeat timing/cancellation are verified off-device.

use crate::{Key, KeyEvent, KeyModifierState, Mods, PhysicalKeyCode};

mod hid;
mod repeat;

pub(crate) use hid::*;
pub(crate) use repeat::*;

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
/// IOKit device-dependent left Option (Alt) modifier mask (`NX_DEVICELALTKEYMASK`, `0x20`).
pub(crate) const NX_DEVICELALTKEYMASK: isize = 0x20;
/// IOKit device-dependent right Option (Alt) modifier mask (`NX_DEVICERALTKEYMASK`, `0x40`).
pub(crate) const NX_DEVICERALTKEYMASK: isize = 0x40;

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

/// Whether `mode` treats the held Option key(s) as Alt rather than layout-composed text or a dead
/// key, combining HID-tracked [`HeldAlt`] with device-dependent `NX_DEVICE*ALTKEYMASK` bits when
/// present in `modifier_flags`.
#[inline]
pub(crate) const fn option_as_alt_applies(
    mode: crate::OptionAsAlt,
    mods: Mods,
    modifier_flags: isize,
    held_alt: HeldAlt,
) -> bool {
    if !mods.alt || mods.ctrl || mods.cmd {
        return false;
    }
    match mode {
        crate::OptionAsAlt::None => false,
        crate::OptionAsAlt::Both => true,
        crate::OptionAsAlt::Left => {
            held_alt.has_left() || (modifier_flags & NX_DEVICELALTKEYMASK) != 0
        }
        crate::OptionAsAlt::Right => {
            held_alt.has_right() || (modifier_flags & NX_DEVICERALTKEYMASK) != 0
        }
    }
}

/// Extracts lock-key state (`CapsLock` from `UIKeyModifierAlphaShift`) into [`KeyModifierState`].
#[inline]
pub(crate) fn map_key_modifier_state(flags: isize) -> KeyModifierState {
    KeyModifierState::default().with_caps_lock((flags & UI_KEY_MODIFIER_ALPHA_SHIFT) != 0)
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
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn map_ui_key(raw: &RawUiKey, pressed: bool) -> Option<MappedKey> {
    map_ui_key_with_option_as_alt(raw, pressed, false)
}

/// Translates a UIKit `UIKey` snapshot like [`map_ui_key`], optionally bypassing Option-composed
/// text and dead keys when `ignore_alt` is `true` (`El::ime_option_as_alt`).
pub(crate) fn map_ui_key_with_option_as_alt(
    raw: &RawUiKey,
    pressed: bool,
    ignore_alt: bool,
) -> Option<MappedKey> {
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
    if let Some(named) = hid::named_key_from_hid(raw.hid_usage)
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
        let typed = if mods.cmd || mods.ctrl || ignore_alt {
            " ".to_owned()
        } else {
            printable_str(&raw.characters).unwrap_or(" ").to_owned()
        };
        let text = pressed.then(|| typed.clone());
        let consumed_input = Mods { alt: !ignore_alt && mods.alt, ..mods };
        let consumed_mods =
            crate::window::consumed_from(false, consumed_input, text.as_deref(), Some(" "));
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
        .or_else(|| hid::numpad_char_from_hid(raw.hid_usage));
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
    } else if ignore_alt {
        // Option acts as Alt: resolve the unmodified base character (preserving Shift / Caps Lock
        // on alphabetic keys) or fall back to the US physical/numpad character so composed glyphs
        // and dead keys arrive as repeatable Alt chords.
        let s = base_printable
            .map(|s| {
                if (mods.shift || modifier_state.caps_lock()) && s.chars().all(char::is_alphabetic)
                {
                    s.to_uppercase()
                } else {
                    s.to_owned()
                }
            })
            .or_else(|| {
                us_fallback.map(|c| {
                    if (mods.shift || modifier_state.caps_lock()) && c.is_ascii_alphabetic() {
                        c.to_ascii_uppercase().to_string()
                    } else {
                        c.to_string()
                    }
                })
            });
        let text = if pressed { s.clone() } else { None };
        let logical = s.map(|key_text| KeyEvent { key: Key::Text(key_text), mods });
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
        let consumed_input = Mods { alt: !ignore_alt && mods.alt, ..mods };
        crate::window::consumed_from(false, consumed_input, text.as_deref(), unmodified)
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
