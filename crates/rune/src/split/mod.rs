//! Lazy WebAssembly code-splitting runtime: typed [`SplitError`], pure [`SplitLoader`] state
//! machine, [`SplitSlot`] integration with [`crate::lazy`], manifest-backed idle prefetching,
//! zero-cost [`hook`] dispatch for headless testing, and browser `wasm32` chunk bridge.

#![forbid(unsafe_code)]

pub mod error;
pub mod hook;
pub mod loader;
pub mod prefetch;
pub mod slot;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod web;

#[cfg(test)]
mod prefetch_tests;
#[cfg(test)]
mod slot_tests;
#[cfg(test)]
mod tests;

pub use error::SplitError;
pub use hook::{SplitHook, SplitHookFuture, SplitHookGuard};
pub use loader::{
    BUILD_ID_LEN, CallerId, ChunkState, DEFAULT_SPLIT_DEADLINE, SplitEffect, SplitEvent,
    SplitLoader, ensure_loaded, is_valid_build_id, reset_stale_build, set_stale_build_waker,
    stale_build, validate_chunk_build_id,
};
pub use prefetch::{
    IdlePrefetchPolicy, IdlePrefetchQueue, chunk_state, idle_prefetch_policy, is_chunk_loaded,
    manifest_chunks, prefetch, prefetch_idle, prefetch_idle_cancel, prefetch_idle_with,
    prefetch_idle_with_policy, set_idle_prefetch_policy, should_skip_idle_prefetch,
};
pub use slot::{
    DEFAULT_SPLIT_MAX_RETRIES, DEFAULT_SPLIT_SLOT_OPTIONS, SplitSlot, slot, slot_with,
};
