//! Lazy WebAssembly code-splitting runtime: typed [`SplitError`], pure [`SplitLoader`] state
//! machine, [`SplitSlot`] integration with [`crate::lazy`], manifest-backed idle prefetching,
//! zero-cost [`hook`] dispatch for headless testing, and browser `wasm32` chunk bridge.

#![forbid(unsafe_code)]

pub mod error;
pub mod hook;
pub mod loader;
pub mod prefetch;
pub mod slot;
#[cfg(target_arch = "wasm32")]
pub mod web;

#[cfg(test)]
mod slot_tests;
#[cfg(test)]
mod tests;

pub use error::SplitError;
pub use hook::{SplitHook, SplitHookFuture, SplitHookGuard};
pub use loader::{
    BUILD_ID_LEN, CallerId, ChunkState, DEFAULT_SPLIT_DEADLINE, SplitEffect, SplitEvent,
    SplitLoader, ensure_loaded, is_valid_build_id, validate_chunk_build_id,
};
pub use prefetch::{
    IdlePrefetchQueue, chunk_state, is_chunk_loaded, manifest_chunks, prefetch, prefetch_idle,
};
pub use slot::{
    DEFAULT_SPLIT_MAX_RETRIES, DEFAULT_SPLIT_SLOT_OPTIONS, SplitSlot, slot, slot_with,
};
