//! Host-supplied physical or native key code fallback exposed through
//! [`Tx::host_key_code`](crate::Tx::host_key_code).

use std::fmt;

use crate::input::key_table::{dom_code, physical_key_from_dom};
use crate::{NativeKeyCode, PhysicalKey, PhysicalKeyCode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum HostKeyCodeInner {
    /// Standard W3C UI Events `KeyboardEvent.code` backed by a `PhysicalKeyCode`
    /// (invariant: `dom_code(code).is_some()`).
    W3c(PhysicalKeyCode),
    /// Platform-specific hardware code when the host supplied no standard W3C code
    /// (invariant: never `NativeKeyCode::Unidentified`).
    Native(NativeKeyCode),
}

/// Host-supplied physical or native key code fallback readable from
/// [`Tx::host_key_code`](crate::Tx::host_key_code) inside key handlers.
///
/// Carries either a canonical W3C UI Events `KeyboardEvent.code` position (for example
/// `"Digit1"`, `"Numpad1"`, `"Backquote"`, `"Minus"`, `"Equal"`, `"MetaLeft"`) or a
/// platform-specific [`NativeKeyCode`] scancode when the host reported no standard W3C code.
///
/// Use this as a zero-allocation `Copy` fallback for shortcuts bound to physical keyboard
/// positions (such as `Ctrl/Cmd+1..9` tab selection or `Ctrl/Cmd+Backquote`) when
/// [`KeyEvent::key`](crate::KeyEvent::key) is layout-dependent or
/// [`Tx::physical_key`](crate::Tx::physical_key) is `None`.
///
/// ```
/// use rune::{HostKeyCode, PhysicalKeyCode};
///
/// let top = HostKeyCode::from_dom_code("Digit1").unwrap();
/// assert_eq!(top.as_str(), Some("Digit1"));
/// assert_eq!(top.digit(), Some(1));
/// assert_eq!(top.main_digit(), Some(1));
/// assert_eq!(top.numpad_digit(), None);
///
/// let pad = HostKeyCode::from_physical_key(PhysicalKeyCode::Numpad1).unwrap();
/// assert_eq!(pad.as_str(), Some("Numpad1"));
/// assert_eq!(pad.digit(), Some(1));
/// assert_eq!(pad.numpad_digit(), Some(1));
/// assert!(pad.is_numpad());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HostKeyCode(HostKeyCodeInner);

impl HostKeyCode {
    /// Builds a [`HostKeyCode`] from a standard [`PhysicalKeyCode`], returning `None` for keys
    /// without a W3C `KeyboardEvent.code` name (such as [`PhysicalKeyCode::Meta`]).
    #[inline]
    pub const fn from_physical_key(key: PhysicalKeyCode) -> Option<Self> {
        if dom_code(key).is_some() {
            Some(Self(HostKeyCodeInner::W3c(key)))
        } else {
            None
        }
    }

    /// Parses a W3C UI Events `KeyboardEvent.code` string (case-sensitive, e.g. `"Digit1"`,
    /// `"Numpad1"`, `"Backquote"`, `"Minus"`, `"Equal"`, `"MetaLeft"`), also normalizing legacy
    /// browser `code` aliases (`"OSLeft"`, `"OSRight"`, `"VolumeUp"`, `"VolumeDown"`,
    /// `"VolumeMute"`). Returns `None` for empty, `"Unidentified"`, or unknown code strings.
    #[inline]
    pub fn from_dom_code(code: &str) -> Option<Self> {
        let key = physical_key_from_dom(code).or(match code {
            "OSLeft" => Some(PhysicalKeyCode::SuperLeft),
            "OSRight" => Some(PhysicalKeyCode::SuperRight),
            "VolumeUp" => Some(PhysicalKeyCode::AudioVolumeUp),
            "VolumeDown" => Some(PhysicalKeyCode::AudioVolumeDown),
            "VolumeMute" => Some(PhysicalKeyCode::AudioVolumeMute),
            _ => None,
        })?;
        Self::from_physical_key(key)
    }

    /// Builds a [`HostKeyCode`] from a platform-specific [`NativeKeyCode`], returning `None` for
    /// [`NativeKeyCode::Unidentified`].
    #[inline]
    pub const fn from_native_key_code(code: NativeKeyCode) -> Option<Self> {
        match code {
            NativeKeyCode::Unidentified => None,
            other => Some(Self(HostKeyCodeInner::Native(other))),
        }
    }

    /// Builds a [`HostKeyCode`] from a [`PhysicalKey`] (such as
    /// [`RawKeyEvent::physical_key`](crate::RawKeyEvent::physical_key)), returning `None` when
    /// neither a W3C code nor a platform scancode is present.
    #[inline]
    pub const fn from_physical(key: PhysicalKey) -> Option<Self> {
        match key {
            PhysicalKey::Code(code) => Self::from_physical_key(code),
            PhysicalKey::Unidentified(native) => Self::from_native_key_code(native),
        }
    }

    /// Translates a `winit::keyboard::PhysicalKey` from any backend (Windows, macOS, Linux,
    /// Android, or Web) into an optional [`HostKeyCode`].
    pub(crate) fn from_winit_physical(key: winit::keyboard::PhysicalKey) -> Option<Self> {
        match key {
            winit::keyboard::PhysicalKey::Code(code) => Self::from_physical_key(code),
            winit::keyboard::PhysicalKey::Unidentified(native) => {
                let mapped = match native {
                    winit::keyboard::NativeKeyCode::Unidentified => NativeKeyCode::Unidentified,
                    winit::keyboard::NativeKeyCode::Android(n) => NativeKeyCode::Android(n),
                    winit::keyboard::NativeKeyCode::MacOS(n) => NativeKeyCode::MacOS(n),
                    winit::keyboard::NativeKeyCode::Windows(n) => NativeKeyCode::Windows(n),
                    winit::keyboard::NativeKeyCode::Xkb(n) => NativeKeyCode::Xkb(n),
                };
                Self::from_native_key_code(mapped)
            }
        }
    }

    /// Canonical W3C UI Events `KeyboardEvent.code` string (`"Digit1"`, `"Numpad1"`,
    /// `"Backquote"`, `"Minus"`, `"Equal"`, `"MetaLeft"`, ...), or `None` when this code holds a
    /// raw platform [`NativeKeyCode`] without a standard W3C name.
    #[inline]
    pub const fn as_str(self) -> Option<&'static str> {
        match self.0 {
            HostKeyCodeInner::W3c(key) => dom_code(key),
            HostKeyCodeInner::Native(_) => None,
        }
    }

    /// Standard [`PhysicalKeyCode`] when this code represents a W3C physical key, or `None` for a
    /// raw platform [`NativeKeyCode`].
    #[inline]
    pub const fn physical_key(self) -> Option<PhysicalKeyCode> {
        match self.0 {
            HostKeyCodeInner::W3c(key) => Some(key),
            HostKeyCodeInner::Native(_) => None,
        }
    }

    /// Platform-specific [`NativeKeyCode`] when this code holds a raw native scancode, or `None`
    /// for a standard W3C physical key.
    #[inline]
    pub const fn native_key_code(self) -> Option<NativeKeyCode> {
        match self.0 {
            HostKeyCodeInner::W3c(_) => None,
            HostKeyCodeInner::Native(code) => Some(code),
        }
    }

    /// Digit `0..=9` for either the top number row (`Digit0..=Digit9`) or numeric keypad
    /// (`Numpad0..=Numpad9`), or `None` for any other key.
    #[inline]
    pub const fn digit(self) -> Option<u8> {
        match self.main_digit() {
            Some(d) => Some(d),
            None => self.numpad_digit(),
        }
    }

    /// Digit `0..=9` for the top number row (`Digit0..=Digit9`) only.
    #[inline]
    pub const fn main_digit(self) -> Option<u8> {
        use PhysicalKeyCode::*;
        match self.0 {
            HostKeyCodeInner::W3c(Digit0) => Some(0),
            HostKeyCodeInner::W3c(Digit1) => Some(1),
            HostKeyCodeInner::W3c(Digit2) => Some(2),
            HostKeyCodeInner::W3c(Digit3) => Some(3),
            HostKeyCodeInner::W3c(Digit4) => Some(4),
            HostKeyCodeInner::W3c(Digit5) => Some(5),
            HostKeyCodeInner::W3c(Digit6) => Some(6),
            HostKeyCodeInner::W3c(Digit7) => Some(7),
            HostKeyCodeInner::W3c(Digit8) => Some(8),
            HostKeyCodeInner::W3c(Digit9) => Some(9),
            _ => None,
        }
    }

    /// Digit `0..=9` for the numeric keypad (`Numpad0..=Numpad9`) only.
    #[inline]
    pub const fn numpad_digit(self) -> Option<u8> {
        use PhysicalKeyCode::*;
        match self.0 {
            HostKeyCodeInner::W3c(Numpad0) => Some(0),
            HostKeyCodeInner::W3c(Numpad1) => Some(1),
            HostKeyCodeInner::W3c(Numpad2) => Some(2),
            HostKeyCodeInner::W3c(Numpad3) => Some(3),
            HostKeyCodeInner::W3c(Numpad4) => Some(4),
            HostKeyCodeInner::W3c(Numpad5) => Some(5),
            HostKeyCodeInner::W3c(Numpad6) => Some(6),
            HostKeyCodeInner::W3c(Numpad7) => Some(7),
            HostKeyCodeInner::W3c(Numpad8) => Some(8),
            HostKeyCodeInner::W3c(Numpad9) => Some(9),
            _ => None,
        }
    }

    /// Whether this key code is W3C `"Backquote"` (`PhysicalKeyCode::Backquote`).
    #[inline]
    pub const fn is_backquote(self) -> bool {
        matches!(self.0, HostKeyCodeInner::W3c(PhysicalKeyCode::Backquote))
    }

    /// Whether this key code is W3C `"Minus"` (`PhysicalKeyCode::Minus`).
    #[inline]
    pub const fn is_minus(self) -> bool {
        matches!(self.0, HostKeyCodeInner::W3c(PhysicalKeyCode::Minus))
    }

    /// Whether this key code is W3C `"Equal"` (`PhysicalKeyCode::Equal`).
    #[inline]
    pub const fn is_equal(self) -> bool {
        matches!(self.0, HostKeyCodeInner::W3c(PhysicalKeyCode::Equal))
    }

    /// Whether this key code belongs to the numeric keypad (`Numpad0..=Numpad9`, `NumpadAdd`,
    /// `NumpadSubtract`, `NumpadEnter`, etc.).
    #[inline]
    pub const fn is_numpad(self) -> bool {
        use PhysicalKeyCode::*;
        matches!(
            self.0,
            HostKeyCodeInner::W3c(
                Numpad0
                    | Numpad1
                    | Numpad2
                    | Numpad3
                    | Numpad4
                    | Numpad5
                    | Numpad6
                    | Numpad7
                    | Numpad8
                    | Numpad9
                    | NumpadAdd
                    | NumpadBackspace
                    | NumpadClear
                    | NumpadClearEntry
                    | NumpadComma
                    | NumpadDecimal
                    | NumpadDivide
                    | NumpadEnter
                    | NumpadEqual
                    | NumpadHash
                    | NumpadMemoryAdd
                    | NumpadMemoryClear
                    | NumpadMemoryRecall
                    | NumpadMemoryStore
                    | NumpadMemorySubtract
                    | NumpadMultiply
                    | NumpadParenLeft
                    | NumpadParenRight
                    | NumpadStar
                    | NumpadSubtract
            )
        )
    }
}

impl fmt::Display for HostKeyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            HostKeyCodeInner::W3c(key) => {
                if let Some(name) = dom_code(key) {
                    f.write_str(name)
                } else {
                    write!(f, "{key:?}")
                }
            }
            HostKeyCodeInner::Native(code) => match code {
                NativeKeyCode::Android(n) => write!(f, "Android({n:#x})"),
                NativeKeyCode::MacOS(n) => write!(f, "MacOS({n:#x})"),
                NativeKeyCode::Windows(n) => write!(f, "Windows({n:#x})"),
                NativeKeyCode::Xkb(n) => write!(f, "Xkb({n:#x})"),
                NativeKeyCode::Unidentified => f.write_str("Unidentified"),
            },
        }
    }
}

#[cfg(test)]
#[path = "host_key_code_tests.rs"]
mod tests;