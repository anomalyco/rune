//! Thread-local suppression latches for native offscreen automation turns.
//!
//! Shared between `rune-core` and host/runtime crates so offscreen turns suppress native dialogs,
//! print sheets, external link/path launches, and synthetic refusal keys without routing through
//! `rune::compose`.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use crate::tls::LocalKey;

#[cfg(not(target_arch = "wasm32"))]
crate::tls::thread_local! {
    static OFFSCREEN_DIALOGS_SUPPRESSED: Cell<usize> = const { Cell::new(0) };
    static OFFSCREEN_REFUSAL_KEYS_SUPPRESSED: Cell<usize> = const { Cell::new(0) };
}

/// Re-entrant, panic-safe guard restoring an offscreen suppression counter on drop.
#[cfg(not(target_arch = "wasm32"))]
pub struct OffscreenGuard(&'static LocalKey<Cell<usize>>);

#[cfg(not(target_arch = "wasm32"))]
impl OffscreenGuard {
    fn enter(key: &'static LocalKey<Cell<usize>>) -> Self {
        key.with(|depth| depth.set(depth.get() + 1));
        Self(key)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for OffscreenGuard {
    fn drop(&mut self) {
        self.0
            .with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Suppresses native dialogs, print sheets, and external link/path launches on the current thread
/// while an offscreen automation turn runs. Re-entrant and panic-safe.
#[cfg(not(target_arch = "wasm32"))]
pub fn suppress_offscreen_dialogs() -> OffscreenGuard {
    OffscreenGuard::enter(&OFFSCREEN_DIALOGS_SUPPRESSED)
}

/// Whether the current thread is inside an offscreen turn that must not activate native UI.
#[cfg(not(target_arch = "wasm32"))]
pub fn offscreen_dialogs_suppressed() -> bool {
    OFFSCREEN_DIALOGS_SUPPRESSED.with(|depth| depth.get() > 0)
}

/// Whether the current thread is inside an offscreen turn that must not activate native UI.
#[cfg(target_arch = "wasm32")]
pub const fn offscreen_dialogs_suppressed() -> bool {
    false
}

/// Drops synthetic `Tx::send_key` requests latched while running an offscreen refusal callback
/// (including any nested `Tx::element_at` or `App::on_panic` hook). Re-entrant and panic-safe.
#[cfg(not(target_arch = "wasm32"))]
pub fn suppress_offscreen_refusal_keys() -> OffscreenGuard {
    OffscreenGuard::enter(&OFFSCREEN_REFUSAL_KEYS_SUPPRESSED)
}

/// Whether the current thread is suppressing synthetic keys inside an offscreen refusal callback.
#[cfg(not(target_arch = "wasm32"))]
pub fn offscreen_refusal_keys_suppressed() -> bool {
    OFFSCREEN_REFUSAL_KEYS_SUPPRESSED.with(|depth| depth.get() > 0)
}

/// Whether the current thread is suppressing synthetic keys inside an offscreen refusal callback.
#[cfg(target_arch = "wasm32")]
pub const fn offscreen_refusal_keys_suppressed() -> bool {
    false
}
