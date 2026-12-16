//! Lean compile-time stub for `crate::credentials` when `desktop-shell` is disabled.
//!
//! Preserves thread-local and process-wide headless runtime tracking (`HeadlessRuntimeGuard`,
//! `note_headless_runtime`, `headless_runtime_noted`, `any_scoped_headless_active`) while
//! omitting OS keystore backends (Keychain, Credential Manager, Secret Service, AndroidKeyStore).

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Why a credential couldn't be read, written or deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialError {
    Empty,
    Invalid,
    Unsupported,
    Denied,
    Failed(String),
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty service or account name"),
            Self::Invalid => f.write_str("the credential can't be stored"),
            Self::Unsupported => f.write_str("this platform has no credential store"),
            Self::Denied => f.write_str("access to the credential store was denied"),
            Self::Failed(why) => write!(f, "credential store failed: {why}"),
        }
    }
}

impl std::error::Error for CredentialError {}

#[cfg(target_os = "android")]
pub(crate) mod android {
    use super::CredentialError;

    #[inline(always)]
    pub(crate) fn parse_error_tag(_tag: &str) -> CredentialError {
        CredentialError::Unsupported
    }

    #[inline(always)]
    pub(crate) fn parse_delete_tag(_tag: &str) -> Result<bool, CredentialError> {
        Err(CredentialError::Unsupported)
    }
}

#[cfg(not(test))]
static HEADLESS_RUNTIME: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
thread_local!(static HEADLESS_RUNTIME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
thread_local!(static SCOPED_HEADLESS_RUNTIME: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) });
static ACTIVE_SCOPED_HEADLESS: AtomicUsize = AtomicUsize::new(0);

/// Scopes headless runtime and headless audio flags to the current thread, restoring both on drop
/// (including during unwind) without latching the process-wide atomics.
#[must_use = "hold the guard for the duration of the scoped headless run"]
pub(crate) struct HeadlessRuntimeGuard {
    prev_runtime: Option<bool>,
    prev_core: Option<bool>,
    #[cfg(feature = "media")]
    prev_audio: Option<bool>,
}

impl HeadlessRuntimeGuard {
    pub(crate) fn enter() -> Self {
        let prev_runtime = SCOPED_HEADLESS_RUNTIME.with(|slot| slot.replace(Some(true)));
        let prev_core = rune_core::headless::swap_headless_for_thread(Some(true));
        rune_core::headless::enter_scoped_headless();
        #[cfg(feature = "media")]
        let prev_audio = crate::audio::swap_headless_audio_for_thread(Some(true));
        ACTIVE_SCOPED_HEADLESS.fetch_add(1, Ordering::Relaxed);
        Self {
            prev_runtime,
            prev_core,
            #[cfg(feature = "media")]
            prev_audio,
        }
    }
}

impl Drop for HeadlessRuntimeGuard {
    fn drop(&mut self) {
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio_for_thread(self.prev_audio);
        rune_core::headless::set_headless_for_thread(self.prev_core);
        rune_core::headless::exit_scoped_headless();
        SCOPED_HEADLESS_RUNTIME.with(|slot| slot.set(self.prev_runtime));
        ACTIVE_SCOPED_HEADLESS.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) fn note_headless_runtime() {
    if SCOPED_HEADLESS_RUNTIME.with(std::cell::Cell::get) == Some(true) {
        return;
    }
    #[cfg(not(test))]
    {
        HEADLESS_RUNTIME.store(true, Ordering::Relaxed);
        rune_core::headless::set_headless(true);
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio(true);
    }
    #[cfg(test)]
    {
        HEADLESS_RUNTIME.with(|h| h.set(true));
        rune_core::headless::set_headless_for_thread(Some(true));
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio_for_thread(Some(true));
    }
}

pub(crate) fn headless_runtime_noted() -> bool {
    if let Some(scoped) = SCOPED_HEADLESS_RUNTIME.with(std::cell::Cell::get) {
        return scoped;
    }
    #[cfg(not(test))]
    {
        HEADLESS_RUNTIME.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    {
        HEADLESS_RUNTIME.with(std::cell::Cell::get)
    }
}

pub(crate) fn any_scoped_headless_active() -> bool {
    ACTIVE_SCOPED_HEADLESS.load(Ordering::Relaxed) > 0
}
