//! Wayland transient-parent and modal dialog attachment before first buffer commit.
//!
//! Supports:
//! - Foreign parents via `zxdg_importer_v2` (`xdg-foreign-unstable-v2`): imports the handle, calls
//!   `zxdg_imported_v2.set_parent_of(wl_surface)`, and runs a bounded `wl_display.sync` roundtrip
//!   to detect an immediate `zxdg_imported_v2.destroyed` rejection.
//! - In-process Rune window parents via `xdg_toplevel.set_parent`.
//! - Optional modal hinting via `xdg_wm_dialog_v1` (`xdg_dialog_v1.set_modal`).
//!
//! Validation and outcome classification live here so they are tested on every host; the Wayland
//! wire protocol lives in `transient/wire.rs`.

use crate::window::spec::{TransientOutcome, is_valid_wayland_handle};

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod wire;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use wire::{TransientGuard, attach};

/// Result of the bounded `wl_display.sync` roundtrip after `import_toplevel` + `set_parent_of`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SyncResult {
    Done,
    TimedOut,
    Failed,
}

/// Validates a raw foreign handle string before issuing `zxdg_importer_v2.import_toplevel`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub fn validate_foreign_handle(handle: &str) -> Result<&str, TransientOutcome> {
    if is_valid_wayland_handle(handle) {
        Ok(handle)
    } else {
        Err(TransientOutcome::ParentGone)
    }
}

/// Classifies the outcome of a foreign `zxdg_importer_v2` import after the bounded sync roundtrip.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub const fn classify_foreign_import(
    destroyed: bool,
    sync: SyncResult,
) -> TransientOutcome {
    if destroyed {
        TransientOutcome::ParentGone
    } else {
        match sync {
            SyncResult::Done | SyncResult::TimedOut => TransientOutcome::Applied,
            SyncResult::Failed => TransientOutcome::Unsupported,
        }
    }
}
