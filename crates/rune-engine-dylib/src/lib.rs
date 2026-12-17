#![forbid(unsafe_code)]
//! Opt-in Layer-1 native desktop development `dylib` for Rune's stable engine crates.
//!
//! Excluded from the root workspace's default/CI members so release binaries and `wasm32` /
//! iOS / Android builds are completely unaffected. When an app opts into shared `dylib`
//! development (`RUNE_DEV_SHARED_DYLIB=1` or `[package.metadata.rune] shared-dylib = true`),
//! compiling this crate once keeps `wgpu`, `rune-window`, `rune-text`, `rune-layout`, and Rune's lower-layer
//! crates in one shared dynamic library so leaf `cdylib` hot-reload links stay fast and share a
//! single allocator, TLS, and static `OnceLock` instance across host and `cdylib`.

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
compile_error!(
    "rune-engine-dylib is a native desktop development dylib and is unsupported on wasm32, iOS, and Android"
);

pub use procwatch;
pub use rune_core;
pub use rune_edit;
pub use rune_gpu;
pub use rune_image;
pub use rune_motion;
pub use rune_paint;
pub use rune_present;
pub use rune_render_core;
pub use rune_render_fx;
pub use rune_spell;
pub use rune_staging;
pub use rune_layout;
pub use rune_text;
pub use rune_transfer;
