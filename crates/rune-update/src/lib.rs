//! Cross-platform self-updater for Rune applications.
//!
//! Pure core modules enforce `#![forbid(unsafe_code)]` and depend at most on `rune-core`, keeping
//! GPU and windowing crates out of updater unit and subprocess builds:
//! - [`model`]: platform, release channel, checksum, payload, and dual-magic patch types.
//! - [`policy`]: pure process-level start/suppression policy (`headless`, `RUNE_DIRS_ROOT`, harness opt-in).
//! - [`machine`]: explicit updater lifecycle state machine including `App::on_quit_request` consent handoff.
//! - [`schedule`]: automatic check cadence, focus-deferral, and staging backoff machines.
//! - [`handoff`]: pure cross-OS `--apply-update` supervisor state machines parameterized over linear resources.
//! - [`feed`]: built-in update feed adapters (`StaticJsonFeed`, `GitHubReleasesFeed`, `ElectronYamlFeed`, `AnomalyFeed`).
//! - [`trust`]: canonical domain-separated Ed25519 signature verification, key rotation, and monotonic `sequence` checks.
//! - [`transport`]: HTTP transport abstraction, streaming [`transport::VerifiedBodyReader`], and optional `rune-http` + OS-native TLS backend.
//! - [`store`], [`hooks`], [`config`], [`service`]: persistence, host hooks, configuration, and off-UI service runner.
//! - [`fault`]: zero-cost deterministic fault-injection plan/ledger under `test-hooks`.
//! - [`tx`]: persistent install locking and transactional bundle swap skeleton.
//! - [`tar_zst`] (desktop, `feature = "tar-zst"`): safe streaming `.tar.zst` unpacker (and packer under `feature = "packaging"`).
//! - [`delta`] (desktop, `feature = "delta"`): dual-magic (`rnpatch-v1` + `ocpatch-v1`) binary delta engine.
//! - [`packaging`] (desktop, `feature = "manifest-sign"` / `feature = "packaging"`): macOS `Info.plist` XML generator and Ed25519-signed `schema: 1` manifest builder.

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    () => {{
        ::std::io::Write::write_all(&mut ::std::io::stderr(), b"\n").ok();
    }};
    ($($arg:tt)*) => {{
        let mut __stderr = ::std::io::stderr().lock();
        ::std::io::Write::write_fmt(&mut __stderr, ::core::format_args!($($arg)*))
            .and_then(|()| ::std::io::Write::write_all(&mut __stderr, b"\n"))
            .ok();
    }};
}

#[cfg(feature = "runtime")]
pub mod config;
#[cfg(feature = "runtime")]
pub mod crypto;
#[cfg(all(
    feature = "ed25519",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod ed25519;
#[cfg(feature = "runtime")]
pub mod fault;
#[cfg(feature = "runtime")]
pub mod feed;
#[cfg(feature = "runtime")]
pub use feed::ChannelSwitch;
#[cfg(feature = "runtime")]
pub mod handoff;
#[cfg(feature = "runtime")]
pub mod hooks;
#[cfg(any(feature = "runtime", feature = "win-install"))]
pub(crate) mod json;
#[cfg(feature = "runtime")]
pub mod machine;
#[cfg(feature = "runtime")]
pub mod model;
#[cfg(feature = "runtime")]
pub mod policy;
#[cfg(feature = "runtime")]
pub mod store;
#[cfg(feature = "runtime")]
pub mod transport;
#[cfg(feature = "runtime")]
pub mod trust;

#[cfg(feature = "runtime")]
pub use crate::crypto::{
    DigestHasher, DigestProvider, Ed25519Verifier, ShaDigestProvider, SignatureVerifier,
    SigningKeySet, VerificationKey, default_digest_provider,
};
#[cfg(feature = "runtime")]
pub use crate::config::{HandoverSpacePolicy, RestartStyle};
#[cfg(feature = "runtime")]
pub use crate::trust::{MacCertificate, MacTeamPolicy};

#[cfg(feature = "in-app")]
pub mod apply;
#[cfg(feature = "in-app")]
pub mod engine;
#[cfg(feature = "in-app")]
pub mod platform;
#[cfg(feature = "in-app")]
pub mod schedule;
#[cfg(feature = "in-app")]
pub mod service;

#[cfg(feature = "native-dialog")]
pub mod dialog;

#[cfg(all(
    feature = "local-tx",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub mod tx;

#[cfg(all(
    any(feature = "tar-zst", feature = "delta"),
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub(crate) mod path_confinement;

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

#[cfg(all(
    feature = "manifest-sign",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub mod packaging;

#[cfg(all(target_os = "linux", feature = "in-app"))]
pub mod linux;

#[cfg(all(
    target_os = "macos",
    any(feature = "local-tx", feature = "macos-privileged-core")
))]
#[path = "tx/macos_files.rs"]
pub(crate) mod macos_tx_files;

#[cfg(all(
    feature = "macos-privileged-core",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub mod privileged;

#[cfg(any(
    all(
        target_os = "macos",
        any(feature = "in-app", feature = "macos-privileged-core")
    ),
    all(
        test,
        feature = "runtime",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    )
))]
pub(crate) mod plist_read;

#[cfg(all(target_os = "macos", feature = "in-app"))]
pub mod macos;

#[cfg(all(windows, feature = "in-app"))]
pub mod windows;

#[cfg(all(windows, feature = "authenticode"))]
pub mod authenticode;

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub mod win_install;

#[cfg(any(
    feature = "ed25519-sign",
    feature = "manifest-sign",
    feature = "packaging",
    test
))]
pub mod zeroize;

/// Returns `true` on desktop targets where native in-app staging and binary patching are supported.
pub const fn is_desktop_target() -> bool {
    !cfg!(any(
        target_arch = "wasm32",
        target_os = "android",
        target_os = "ios"
    ))
}

#[cfg(all(test, feature = "runtime"))]
mod tests;
