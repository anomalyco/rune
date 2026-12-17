//! Lowered pure-Rust web erasure modules (in-canvas overlays/windows, shared-island runtime,
//! runtime startup, and `ErasedWebApp`) shared with `platform::web` and `platform::web_math`.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod app;
#[doc(hidden)] pub mod geom;
#[doc(hidden)] pub mod islands;
#[doc(hidden)] pub mod overlay;
#[doc(hidden)] pub mod runtime_start;
#[doc(hidden)] pub mod window;
