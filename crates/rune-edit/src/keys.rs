//! Key events and modifier types re-exported verbatim from [`rune_core::keys`].

pub use rune_core::keys::{
    Key, KeyEvent, KeyModifierState, KeyPlatform, KeySide, MediaKey, Modifier, Mods,
};
#[doc(hidden)]
pub use rune_core::keys::{ALT, CTRL, HYPER, PRIMARY, SHIFT, SUPER, fold, held};
