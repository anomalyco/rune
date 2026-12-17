//! Process-wide accessibility environment configuration (`RUNE_DISABLE_A11Y`, `RUNE_A11Y_LOG`).

use std::sync::OnceLock;

/// Parses `RUNE_DISABLE_A11Y`: returns `true` for `"1"`, `"true"`, `"on"`, or `"yes"`
/// (trimmed, ASCII case-insensitive) and `false` for `"0"`, `"false"`, `"off"`, `"no"`,
/// empty, or unknown values.
#[doc(hidden)] pub fn parse_disable_a11y_env(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "1"
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.eq_ignore_ascii_case("yes")
}

/// Whether OS accessibility is disabled for this process via `RUNE_DISABLE_A11Y`.
///
/// Cached once per process in a [`OnceLock`] via [`rune_core::env::var`] (default `false`).
/// When `true`, desktop OS accessibility adapters and host/overlay `FrameStage::A11y` turns
/// are skipped so assistive tools never latch accessibility active, while direct
/// [`crate::Runtime::accessibility_tree`] calls remain unaffected.
#[doc(hidden)]
pub fn env_a11y_disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| {
        rune_core::env::var("RUNE_DISABLE_A11Y")
            .as_deref()
            .is_some_and(parse_disable_a11y_env)
    })
}

/// `RUNE_A11Y_LOG=1`: log activations, actions and updates to stderr.
#[doc(hidden)] pub fn log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| rune_core::env::var_os("RUNE_A11Y_LOG").is_some_and(|v| v != "0"))
}
