#![forbid(unsafe_code)]
//! Opt-in Layer-2 native desktop development `dylib` facade over [`rune`] and
//! [`rune_engine_dylib`].
//!
//! Excluded from the root workspace's default/CI members so release binaries and `wasm32` /
//! iOS / Android builds are completely unaffected. Linking both the host executable and each
//! hot-reloaded `cdylib` generation against this shared `dylib` avoids statically re-linking
//! `rune` on every save while guaranteeing a single allocator, single `TypeId`/TLS address space,
//! and exact [`RUNE_DYLIB_ABI_HASH`] verification across host and `cdylib`.

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
compile_error!(
    "rune-dylib is a native desktop development dylib and is unsupported on wasm32, iOS, and Android"
);

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub use rune::*;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub use rune_engine_dylib;
#[cfg(all(
    feature = "kit",
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))
))]
pub use rune_kit;

/// Deterministic ABI hash stamped into this shared `dylib` build (`rune::hot::RUNE_DYLIB_ABI_HASH`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub const RUNE_DYLIB_ABI_HASH: u64 = rune::hot::RUNE_DYLIB_ABI_HASH;
