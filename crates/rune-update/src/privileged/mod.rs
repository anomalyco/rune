//! Shared, UI-free protocol, configuration validation, LaunchDaemon plist rendering, and public
//! macOS XPC transport for the opt-in privileged updater helper (`SMAppService` + XPC).
//!
//! Enabled by the non-default `macos-privileged-core` feature (and implied by `privileged-helper`).
//! Links zero `AppKit`, `Foundation`, `CoreServices`, `rune-objc`, `rune-http`, or `rune-core` so
//! the root `LaunchDaemon` crate (`rune-update-helper`) can depend on it safely.

pub mod config;
pub mod plist;
pub mod protocol;

#[cfg(target_os = "macos")]
pub mod xpc;

/// File-only macOS swap/commit/rollback primitives (no `LSRegisterURL` or `AppKit`).
#[cfg(target_os = "macos")]
pub mod tx_files {
    pub use crate::macos_tx_files::{
        commit_files, flock_exclusive_nonblocking, is_swap_unsupported, open_dir_nofollow,
        renamex_swap, rollback_swap_strict,
    };
}

/// Pure-Rust `Info.plist` reader (XML and `bplist00`, zero `PlistBuddy` subprocess fallback).
#[cfg(target_os = "macos")]
pub mod plist_read {
    pub use crate::plist_read::{
        DEFAULT_VERSION_KEY, read_plist_identity, read_plist_identity_with_key, read_plist_string,
        validate_plist_key,
    };
}

pub use config::{
    MAX_BUNDLE_PROGRAM_LEN, MAX_ERROR_LEN, MAX_IDENTIFIER_LEN, MAX_META_FIELD_LEN,
    MAX_SIG_B64_LEN, MAX_VERSION_LEN, PrivilegedHelperConfig, build_privileged_requirement,
    validate_bundle_program, validate_developer_id_teams, validate_mac_identifier,
    validate_mac_team_id, validate_plist_name,
};
pub use plist::render_launch_daemon_plist;
pub use protocol::{
    Ed25519ArchiveSig, HelperError, HelperErrorCode, HelperStateKind, HelperStatus,
    PROTOCOL_VERSION, Reply, Request, TOKEN_LEN, TxToken,
};
