//! Lazy WebAssembly code-splitting runtime: typed [`SplitError`], pure [`SplitLoader`] state
//! machine, zero-cost [`hook`] dispatch for headless testing, and browser `wasm32` chunk bridge.

#![forbid(unsafe_code)]

pub mod error;
pub mod hook;
pub mod loader;
#[cfg(target_arch = "wasm32")]
pub mod web;

#[cfg(test)]
mod tests;

pub use error::SplitError;
pub use hook::{SplitHook, SplitHookFuture, SplitHookGuard};
pub use loader::{
    BUILD_ID_LEN, CallerId, ChunkState, DEFAULT_SPLIT_DEADLINE, SplitEffect, SplitEvent,
    SplitLoader, ensure_loaded, is_valid_build_id, validate_chunk_build_id,
};