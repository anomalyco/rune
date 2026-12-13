//! Committed pure-Rust deterministic torture and fuzz suites for `rune-update`.

#![forbid(unsafe_code)]

pub(crate) mod rng;

mod handoff_machine_torture;
mod machine_torture;
#[cfg(feature = "in-app")]
mod schedule_torture;

#[cfg(all(
    feature = "tar-zst",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod tar_zst_torture;

#[cfg(all(
    feature = "diff",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod delta_torture;
