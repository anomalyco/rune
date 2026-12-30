//! Committed pure-Rust deterministic torture and fuzz suites for `rune-update`.

#![forbid(unsafe_code)]

pub(crate) mod rng;

mod crypto_provider_tests;
mod handoff_machine_torture;
mod mac_team_policy_tests;
mod machine_torture;
mod msix_guard_tests;
#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
mod plist_version_key_tests;
#[cfg(feature = "in-app")]
mod platform_builder_tests;
#[cfg(feature = "in-app")]
mod schedule_torture;

#[cfg(all(
    feature = "net",
    feature = "ed25519-sign",
    feature = "electron-yaml",
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod core_parity_torture;
#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod durability_hooks_torture;
#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod durability_hooks_torture_extra;
#[cfg(all(
    feature = "in-app",
    feature = "sha",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod durability_hooks_torture_p1;
#[cfg(all(
    feature = "in-app",
    feature = "sha",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod durability_hooks_torture_p2;
#[cfg(all(
    feature = "net",
    feature = "ed25519-sign",
    feature = "electron-yaml",
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod engine_stage_torture;
#[cfg(all(
    feature = "net",
    feature = "ed25519-sign",
    feature = "electron-yaml",
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod feed_crypto_torture;
#[cfg(all(
    feature = "net",
    feature = "ed25519-sign",
    feature = "electron-yaml",
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod loopback_server;
#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod channel_receipt_tests;
#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod channel_switch_tests;
#[cfg(all(
    feature = "in-app",
    feature = "sha",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod idle_timeout_tests;
#[cfg(all(
    feature = "in-app",
    feature = "sha",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod resume_download_tests;
#[cfg(all(
    feature = "in-app",
    feature = "sha",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod supersede_download_tests;
#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod handover_service_tests;
#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod auto_install_hook_tests;
#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod install_cancel_tests;
#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod quiet_period_tests;
#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod ready_refresh_tests;
#[cfg(all(
    feature = "in-app",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod service_store_torture;

#[cfg(all(
    feature = "delta",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod path_confinement_tests;

#[cfg(all(
    feature = "tar-zst",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod tar_zst_torture;

#[cfg(all(
    feature = "packaging",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod tar_zst_pack_tests;

#[cfg(all(
    feature = "diff",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod delta_torture;

#[cfg(all(
    feature = "manifest-sign",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod packaging_torture;

#[cfg(all(windows, feature = "in-app"))]
mod windows_fast_identity_tests;
#[cfg(all(windows, feature = "in-app"))]
mod windows_recovery_torture;
