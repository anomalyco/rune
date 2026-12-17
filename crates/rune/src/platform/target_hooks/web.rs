//! Lowered pure-Rust web erasure modules (in-canvas overlays/windows, shared-island runtime,
//! runtime startup, and `ErasedWebApp`) shared with `platform::web` and `platform::web_math`.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

#[cfg(target_arch = "wasm32")]
pub(crate) mod app;
pub(crate) mod geom;
pub(crate) mod islands;
pub(crate) mod overlay;
pub(crate) mod runtime_start;
pub(crate) mod window;
