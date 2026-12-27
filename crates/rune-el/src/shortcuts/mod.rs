pub mod double_tap;
pub mod hold;
pub mod keys;
pub mod parse;
pub use keys::{PhysicalKeyCode, keyboard_layout_generation, modifier_keycaps};
#[doc(hidden)] pub use keys::us_char;
pub use double_tap::{DEFAULT_DOUBLE_PRESS_INTERVAL, DoublePress, ShortcutModifier};
pub use hold::{GlobalShortcutEvent, ShortcutPhase};
pub use parse::Shortcut;

/// An opaque registration, unique within this process. It is not an accelerator hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShortcutId(#[doc(hidden)] pub u32);

/// Registration failures callers can act on without inspecting platform error strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutError {
    Conflict,
    Unsupported,
    InvalidAccelerator(String),
    /// Runtime registration requires a running app. Static builders work before run().
    NotRunning,
    UnknownId,
    /// The user declined the portal's shortcut permission dialog.
    PermissionDenied,
    Backend(String),
}

impl std::fmt::Display for ShortcutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict => f.write_str("shortcut is already registered"),
            Self::Unsupported => f.write_str("global shortcuts are unsupported in this desktop session"),
            Self::InvalidAccelerator(s) => write!(f, "invalid accelerator: {s}"),
            Self::NotRunning => f.write_str("the shortcut's app is not running"),
            Self::UnknownId => f.write_str("unknown shortcut registration"),
            Self::PermissionDenied => f.write_str("shortcut permission was declined"),
            Self::Backend(s) => write!(f, "shortcut backend: {s}"),
        }
    }
}
impl std::error::Error for ShortcutError {}

/// What a global shortcut registration listens for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum Trigger {
    Chord(Shortcut),
    DoublePress(DoublePress),
}

impl Trigger {
    #[doc(hidden)] pub fn conflicts_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Chord(a), Self::Chord(b)) => a == b,
            (Self::DoublePress(a), Self::DoublePress(b)) => a.modifier().conflicts_with(b.modifier()),
            _ => false,
        }
    }
}


impl crate::Tx {
    /// Wayland's compositor-issued token for this shortcut activation. Forward it to
    /// `AppHandle::activate(token)` to show and focus the quick panel. None on other backends.
    pub fn activation_token(&self) -> Option<&str> { self.cold().and_then(|cold| cold.shortcut_activation_token.as_deref()) }
}
