//! Process-wide accessibility environment configuration (`RUNE_DISABLE_A11Y`, `RUNE_A11Y_LOG`).

use std::sync::OnceLock;

#[doc(hidden)]
pub use crate::runtime::semantic::host_bridge::{env_a11y_disabled, parse_disable_a11y_env};

/// `RUNE_A11Y_LOG=1`: log activations, actions and updates to stderr.
#[doc(hidden)] pub fn log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| rune_core::env::var_os("RUNE_A11Y_LOG").is_some_and(|v| v != "0"))
}
