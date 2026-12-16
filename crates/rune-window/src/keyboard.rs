//! Keyboard physical key codes, logical keys, modifiers, key events, and scancode tables.

mod named_key;
pub mod scancode;
mod smol_str;

pub use named_key::NamedKey;
pub use scancode::PhysicalKeyExtScancode;
pub use smol_str::SmolStr;

use std::fmt;

use rune_alloc::bitflags;

use crate::event::ElementState;

/// Platform-native physical scancode when a key does not map to a known [`KeyCode`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NativeKeyCode {
    Unidentified,
    Android(u32),
    MacOS(u16),
    Windows(u16),
    Xkb(u32),
}

impl fmt::Debug for NativeKeyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unidentified => f.write_str("Unidentified"),
            Self::Android(code) => write!(f, "Android(0x{code:04x})"),
            Self::MacOS(code) => write!(f, "MacOS(0x{code:04x})"),
            Self::Windows(code) => write!(f, "Windows(0x{code:04x})"),
            Self::Xkb(code) => write!(f, "Xkb(0x{code:04x})"),
        }
    }
}

/// Platform-native logical key identifier when a key does not map to a [`NamedKey`] or character.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NativeKey {
    Unidentified,
    Android(u32),
    MacOS(u16),
    Windows(u16),
    Xkb(u32),
    Web(SmolStr),
}

impl fmt::Debug for NativeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unidentified => f.write_str("Unidentified"),
            Self::Android(code) => write!(f, "Android(0x{code:04x})"),
            Self::MacOS(code) => write!(f, "MacOS(0x{code:04x})"),
            Self::Windows(code) => write!(f, "Windows(0x{code:04x})"),
            Self::Xkb(code) => write!(f, "Xkb(0x{code:04x})"),
            Self::Web(name) => write!(f, "Web({name:?})"),
        }
    }
}

impl From<NativeKeyCode> for NativeKey {
    fn from(code: NativeKeyCode) -> Self {
        match code {
            NativeKeyCode::Unidentified => Self::Unidentified,
            NativeKeyCode::Android(n) => Self::Android(n),
            NativeKeyCode::MacOS(n) => Self::MacOS(n),
            NativeKeyCode::Windows(n) => Self::Windows(n),
            NativeKeyCode::Xkb(n) => Self::Xkb(n),
        }
    }
}

impl PartialEq<NativeKey> for NativeKeyCode {
    fn eq(&self, other: &NativeKey) -> bool {
        match (*self, other) {
            (Self::Unidentified, NativeKey::Unidentified) => true,
            (Self::Android(a), NativeKey::Android(b)) => a == *b,
            (Self::MacOS(a), NativeKey::MacOS(b)) => a == *b,
            (Self::Windows(a), NativeKey::Windows(b)) => a == *b,
            (Self::Xkb(a), NativeKey::Xkb(b)) => a == *b,
            _ => false,
        }
    }
}

impl PartialEq<NativeKeyCode> for NativeKey {
    fn eq(&self, other: &NativeKeyCode) -> bool {
        other == self
    }
}

/// Physical key position on the keyboard, independent of the active OS keyboard layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PhysicalKey {
    /// A known W3C DOM physical key code.
    Code(KeyCode),
    /// A key without a standard [`KeyCode`], carrying the raw platform scancode.
    Unidentified(NativeKeyCode),
}

impl From<KeyCode> for PhysicalKey {
    #[inline]
    fn from(code: KeyCode) -> Self {
        Self::Code(code)
    }
}

impl From<NativeKeyCode> for PhysicalKey {
    #[inline]
    fn from(code: NativeKeyCode) -> Self {
        Self::Unidentified(code)
    }
}

impl PartialEq<KeyCode> for PhysicalKey {
    #[inline]
    fn eq(&self, other: &KeyCode) -> bool {
        matches!(self, Self::Code(code) if code == other)
    }
}

impl PartialEq<PhysicalKey> for KeyCode {
    #[inline]
    fn eq(&self, other: &PhysicalKey) -> bool {
        other == self
    }
}

impl PartialEq<NativeKeyCode> for PhysicalKey {
    #[inline]
    fn eq(&self, other: &NativeKeyCode) -> bool {
        matches!(self, Self::Unidentified(code) if code == other)
    }
}

impl PartialEq<PhysicalKey> for NativeKeyCode {
    #[inline]
    fn eq(&self, other: &PhysicalKey) -> bool {
        other == self
    }
}

/// Standard W3C UI Events physical key codes (layout-independent key positions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum KeyCode {
    Backquote,
    Backslash,
    BracketLeft,
    BracketRight,
    Comma,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    Equal,
    IntlBackslash,
    IntlRo,
    IntlYen,
    KeyA,
    KeyB,
    KeyC,
    KeyD,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyS,
    KeyT,
    KeyU,
    KeyV,
    KeyW,
    KeyX,
    KeyY,
    KeyZ,
    Minus,
    Period,
    Quote,
    Semicolon,
    Slash,
    AltLeft,
    AltRight,
    Backspace,
    CapsLock,
    ContextMenu,
    ControlLeft,
    ControlRight,
    Enter,
    SuperLeft,
    SuperRight,
    ShiftLeft,
    ShiftRight,
    Space,
    Tab,
    Convert,
    KanaMode,
    Lang1,
    Lang2,
    Lang3,
    Lang4,
    Lang5,
    NonConvert,
    Delete,
    End,
    Help,
    Home,
    Insert,
    PageDown,
    PageUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    NumLock,
    Numpad0,
    Numpad1,
    Numpad2,
    Numpad3,
    Numpad4,
    Numpad5,
    Numpad6,
    Numpad7,
    Numpad8,
    Numpad9,
    NumpadAdd,
    NumpadBackspace,
    NumpadClear,
    NumpadClearEntry,
    NumpadComma,
    NumpadDecimal,
    NumpadDivide,
    NumpadEnter,
    NumpadEqual,
    NumpadHash,
    NumpadMemoryAdd,
    NumpadMemoryClear,
    NumpadMemoryRecall,
    NumpadMemoryStore,
    NumpadMemorySubtract,
    NumpadMultiply,
    NumpadParenLeft,
    NumpadParenRight,
    NumpadStar,
    NumpadSubtract,
    Escape,
    Fn,
    FnLock,
    PrintScreen,
    ScrollLock,
    Pause,
    BrowserBack,
    BrowserFavorites,
    BrowserForward,
    BrowserHome,
    BrowserRefresh,
    BrowserSearch,
    BrowserStop,
    Eject,
    LaunchApp1,
    LaunchApp2,
    LaunchMail,
    MediaPlayPause,
    MediaSelect,
    MediaStop,
    MediaTrackNext,
    MediaTrackPrevious,
    Power,
    Sleep,
    AudioVolumeDown,
    AudioVolumeMute,
    AudioVolumeUp,
    WakeUp,
    Meta,
    Hyper,
    Turbo,
    Abort,
    Resume,
    Suspend,
    Again,
    Copy,
    Cut,
    Find,
    Open,
    Paste,
    Props,
    Select,
    Undo,
    Hiragana,
    Katakana,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    F25,
    F26,
    F27,
    F28,
    F29,
    F30,
    F31,
    F32,
    F33,
    F34,
    F35,
}

/// Logical meaning of a key press after keyboard layout translation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key<Str = SmolStr> {
    /// A standard non-character key (Enter, Escape, ArrowUp, F1, ...).
    Named(NamedKey),
    /// A printable character or grapheme string produced by the key.
    Character(Str),
    /// A platform-specific key that could not be mapped to a [`NamedKey`] or character.
    Unidentified(NativeKey),
    /// A dead key (combining accent), optionally carrying its base combining character.
    Dead(Option<char>),
}

impl Key<SmolStr> {
    /// Convenience constructor for [`Key::Character`] from any string type.
    #[inline]
    pub fn character(s: impl Into<SmolStr>) -> Self {
        Self::Character(s.into())
    }

    /// Borrows this key as `Key<&str>` without allocating.
    #[inline]
    pub fn as_ref(&self) -> Key<&str> {
        match self {
            Self::Named(n) => Key::Named(*n),
            Self::Character(s) => Key::Character(s.as_str()),
            Self::Unidentified(u) => Key::Unidentified(u.clone()),
            Self::Dead(ch) => Key::Dead(*ch),
        }
    }

    /// Returns the text produced by this key, if it is a character or text-bearing named key.
    #[inline]
    pub fn to_text(&self) -> Option<&str> {
        match self {
            Self::Character(s) => Some(s.as_str()),
            Self::Named(named) => named.to_text(),
            Self::Unidentified(_) | Self::Dead(_) => None,
        }
    }
}

impl From<NamedKey> for Key {
    #[inline]
    fn from(named: NamedKey) -> Self {
        Self::Named(named)
    }
}

impl From<NativeKey> for Key {
    #[inline]
    fn from(native: NativeKey) -> Self {
        Self::Unidentified(native)
    }
}

/// Physical region of the keyboard where a key is located.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum KeyLocation {
    #[default]
    Standard,
    Left,
    Right,
    Numpad,
}

bitflags! {
    /// Active keyboard modifier and lock bits.
    ///
    /// Bit layout preserves Rune's 10-modifier model including lock keys (`CAPS_LOCK`,
    /// `NUM_LOCK`, `SCROLL_LOCK`), `ALT_GRAPH`, `HYPER`, and distinct Linux `XKB_META`.
    #[derive(Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct ModifiersState: u32 {
        /// Shift modifier.
        const SHIFT = 0b100;
        /// Control modifier.
        const CONTROL = 0b100 << 3;
        /// Alt / Option modifier.
        const ALT = 0b100 << 6;
        /// Super / Command / Windows modifier.
        const SUPER = 0b100 << 9;
        /// Caps Lock toggle is active.
        const CAPS_LOCK = 0b100 << 12;
        /// Num Lock toggle is active.
        const NUM_LOCK = 0b100 << 15;
        /// Scroll Lock toggle is active.
        const SCROLL_LOCK = 0b100 << 18;
        /// AltGraph (`AltGr` / `ISO_Level3_Shift`) modifier is active.
        const ALT_GRAPH = 0b100 << 21;
        /// Hyper modifier is active (Linux XKB `Hyper` / DOM `"Hyper"`, distinct from `SUPER`).
        const HYPER = 0b100 << 24;
        /// Linux XKB virtual `Meta` modifier is active on a distinct bit from `ALT` and `SUPER`.
        const XKB_META = 0b100 << 27;
    }
}

impl ModifiersState {
    /// Returns `true` if Shift is active.
    #[inline]
    pub const fn shift_key(self) -> bool {
        self.intersects(Self::SHIFT)
    }

    /// Returns `true` if Control is active.
    #[inline]
    pub const fn control_key(self) -> bool {
        self.intersects(Self::CONTROL)
    }

    /// Returns `true` if Alt / Option is active.
    #[inline]
    pub const fn alt_key(self) -> bool {
        self.intersects(Self::ALT)
    }

    /// Returns `true` if Super / Command / Windows is active.
    #[inline]
    pub const fn super_key(self) -> bool {
        self.intersects(Self::SUPER)
    }

    /// Returns `true` if Caps Lock is active.
    #[inline]
    pub const fn caps_lock(self) -> bool {
        self.intersects(Self::CAPS_LOCK)
    }

    /// Returns `true` if Num Lock is active.
    #[inline]
    pub const fn num_lock(self) -> bool {
        self.intersects(Self::NUM_LOCK)
    }

    /// Returns `true` if Scroll Lock is active.
    #[inline]
    pub const fn scroll_lock(self) -> bool {
        self.intersects(Self::SCROLL_LOCK)
    }

    /// Returns `true` if AltGraph is active.
    #[inline]
    pub const fn alt_graph(self) -> bool {
        self.intersects(Self::ALT_GRAPH)
    }

    /// Returns `true` if Hyper is active.
    #[inline]
    pub const fn hyper_key(self) -> bool {
        self.intersects(Self::HYPER)
    }

    /// Returns `true` if Linux XKB's distinct virtual Meta modifier is active.
    #[inline]
    pub const fn xkb_meta_key(self) -> bool {
        self.intersects(Self::XKB_META)
    }
}

/// Press state reported for an individual left/right modifier key.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModifiersKeyState {
    /// The modifier key is known to be pressed.
    Pressed,
    /// The modifier key is released or its sided state is unavailable.
    #[default]
    Unknown,
}

bitflags! {
    /// Sided modifier key press metadata carried by [`Modifiers`].
    #[derive(Default, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct ModifiersKeys: u8 {
        const LSHIFT = 1 << 0;
        const RSHIFT = 1 << 1;
        const LALT = 1 << 2;
        const RALT = 1 << 3;
        const LCONTROL = 1 << 4;
        const RCONTROL = 1 << 5;
        const LSUPER = 1 << 6;
        const RSUPER = 1 << 7;
    }
}

crate::impl_flags_debug!(ModifiersState, ModifiersKeys);

/// Snapshot of keyboard modifier flags plus optional left/right modifier key states.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Modifiers {
    state: ModifiersState,
    pressed_mods: ModifiersKeys,
}

impl Modifiers {
    /// Creates a [`Modifiers`] value from active modifier flags and sided press metadata.
    #[inline]
    pub const fn new(state: ModifiersState, pressed_mods: ModifiersKeys) -> Self {
        Self { state, pressed_mods }
    }

    /// Returns the active [`ModifiersState`] bitflags.
    #[inline]
    pub const fn state(&self) -> ModifiersState {
        self.state
    }

    /// Returns the state of the left Shift key.
    #[inline]
    pub const fn lshift_state(&self) -> ModifiersKeyState {
        self.mod_state(ModifiersKeys::LSHIFT)
    }

    /// Returns the state of the right Shift key.
    #[inline]
    pub const fn rshift_state(&self) -> ModifiersKeyState {
        self.mod_state(ModifiersKeys::RSHIFT)
    }

    /// Returns the state of the left Alt key.
    #[inline]
    pub const fn lalt_state(&self) -> ModifiersKeyState {
        self.mod_state(ModifiersKeys::LALT)
    }

    /// Returns the state of the right Alt key.
    #[inline]
    pub const fn ralt_state(&self) -> ModifiersKeyState {
        self.mod_state(ModifiersKeys::RALT)
    }

    /// Returns the state of the left Control key.
    #[inline]
    pub const fn lcontrol_state(&self) -> ModifiersKeyState {
        self.mod_state(ModifiersKeys::LCONTROL)
    }

    /// Returns the state of the right Control key.
    #[inline]
    pub const fn rcontrol_state(&self) -> ModifiersKeyState {
        self.mod_state(ModifiersKeys::RCONTROL)
    }

    /// Returns the state of the left Super key.
    #[inline]
    pub const fn lsuper_state(&self) -> ModifiersKeyState {
        self.mod_state(ModifiersKeys::LSUPER)
    }

    /// Returns the state of the right Super key.
    #[inline]
    pub const fn rsuper_state(&self) -> ModifiersKeyState {
        self.mod_state(ModifiersKeys::RSUPER)
    }

    #[inline]
    const fn mod_state(&self, key: ModifiersKeys) -> ModifiersKeyState {
        if self.pressed_mods.contains(key) {
            ModifiersKeyState::Pressed
        } else {
            ModifiersKeyState::Unknown
        }
    }
}

impl From<ModifiersState> for Modifiers {
    #[inline]
    fn from(state: ModifiersState) -> Self {
        Self { state, pressed_mods: ModifiersKeys::empty() }
    }
}

/// A keyboard press or release event targeting a window.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyEvent {
    /// Layout-independent physical key position.
    pub physical_key: PhysicalKey,
    /// Layout-resolved logical key meaning.
    pub logical_key: Key,
    /// Text inserted by this key press, if any (ignoring control-only combinations).
    pub text: Option<SmolStr>,
    /// Keyboard region where the key resides (standard, left, right, numpad).
    pub location: KeyLocation,
    /// Whether the key was pressed or released.
    pub state: ElementState,
    /// `true` if this event is an OS auto-repeat.
    pub repeat: bool,
    /// Text produced with all active modifiers applied (including Ctrl/Alt/Super).
    pub text_with_all_modifiers: Option<SmolStr>,
    /// Logical key as if no modifiers were held (for shortcut matching across layouts).
    pub key_without_modifiers: Key,
}

/// Compatibility extension trait for modifier-supplemental key fields.
pub trait KeyEventExtModifierSupplement {
    /// Identical to [`KeyEvent::text`], except active modifiers (such as Ctrl) are applied.
    fn text_with_all_modifiers(&self) -> Option<&str>;

    /// Identical to [`KeyEvent::logical_key`], ignoring active modifiers.
    fn key_without_modifiers(&self) -> Key;
}

impl KeyEventExtModifierSupplement for KeyEvent {
    #[inline]
    fn text_with_all_modifiers(&self) -> Option<&str> {
        self.text_with_all_modifiers.as_deref()
    }

    #[inline]
    fn key_without_modifiers(&self) -> Key {
        self.key_without_modifiers.clone()
    }
}