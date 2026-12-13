//! Cross-platform self-updater core for Rune applications.
//!
//! Provides pure, zero-GPU, zero-windowing primitives that depend at most on `rune-core`:
//! - [`model`]: platform, release channel, checksum, payload, and dual-magic patch types.
//! - [`policy`]: pure process-level start/suppression policy (`headless`, `RUNE_DIRS_ROOT`, harness opt-in).
//! - [`machine`]: explicit updater lifecycle state machine including `App::on_quit_request` consent handoff.
//! - [`schedule`]: automatic check cadence, focus-deferral, and staging backoff machines.
//! - [`handoff`]: pure cross-OS `--apply-update` supervisor state machines parameterized over linear resources.
//! - [`tar_zst`] (desktop, `feature = "tar-zst"`): `#![forbid(unsafe_code)]` streaming `.tar.zst` unpacker (and deterministic packer under `feature = "packaging"`).
//! - [`delta`] (desktop, `feature = "delta"`): `#![forbid(unsafe_code)]` dual-magic (`rnpatch-v1` + `ocpatch-v1`) binary delta engine.

#![forbid(unsafe_code)]

pub mod handoff;
pub mod machine;
pub mod model;
pub mod policy;
#[cfg(feature = "in-app")]
pub mod schedule;

#[cfg(all(
    feature = "tar-zst",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub mod tar_zst;

#[cfg(all(
    feature = "delta",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub mod delta;

/// Returns `true` on desktop targets where native in-app staging and binary patching are supported.
pub const fn is_desktop_target() -> bool {
    !cfg!(any(
        target_arch = "wasm32",
        target_os = "android",
        target_os = "ios"
    ))
}

#[cfg(test)]
mod tests;
