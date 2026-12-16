//! JavaScript `Promise` <-> Rust `Future` bridge for browser `wasm32` targets.
//!
//! Re-exports [`js_sys::futures`] directly (matching `wasm-bindgen-futures` 0.4.79's own shim) so
//! workspace crates can drop `wasm-bindgen-futures` while preserving `atomics`
//! (`Atomics.waitAsync`) cross-thread wakeups, JSPI `spawn_promising` context inheritance, and
//! `PanicError` rejection under `panic=unwind`. Serves as the single workspace seam if `js-sys`'s
//! default `std` feature is ever retired later.

#![forbid(unsafe_code)]

pub use js_sys::futures::{JsFuture, future_to_promise, spawn_local};
