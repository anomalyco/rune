//! Lean compile-time stub for `crate::credentials` when `desktop-shell` is disabled.
//!
//! Preserves thread-local and process-wide headless runtime tracking (`HeadlessRuntimeGuard`,
//! `note_headless_runtime`, `headless_runtime_noted`, `any_scoped_headless_active`) while
//! omitting OS keystore backends (Keychain, Credential Manager, Secret Service, AndroidKeyStore).

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::fmt;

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
#[doc(hidden)] pub mod android {
    use super::CredentialError;

    #[inline(always)]
    #[doc(hidden)] pub fn parse_error_tag(_tag: &str) -> CredentialError {
        CredentialError::Unsupported
    }

    #[inline(always)]
    #[doc(hidden)] pub fn parse_delete_tag(_tag: &str) -> Result<bool, CredentialError> {
        Err(CredentialError::Unsupported)
    }
}

#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::headless_run::{
    HeadlessRuntimeGuard, any_scoped_headless_active, headless_runtime_noted, note_headless_runtime,
};
