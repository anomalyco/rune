//! Lazy WebAssembly code-splitting runtime: typed [`SplitError`], pure [`SplitLoader`] state
//! machine, [`SplitSlot`] integration with [`crate::lazy`], manifest-backed idle prefetching,
//! zero-cost [`hook`] dispatch for headless testing, and browser `wasm32` chunk bridge.

// Lower `forbid` to `deny` only when `call`'s split out-pointer FFI helpers (and their unit
// tests) are compiled; every other build and every sibling submodule stay forbidden.
#![cfg_attr(
    not(any(all(target_arch = "wasm32", rune_wasm_split), test)),
    forbid(unsafe_code)
)]
#![cfg_attr(
    any(all(target_arch = "wasm32", rune_wasm_split), test),
    deny(unsafe_code)
)]

#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
mod call;
#[forbid(unsafe_code)]
pub mod error;
#[forbid(unsafe_code)]
pub mod hook;
#[forbid(unsafe_code)]
pub mod loader;
#[forbid(unsafe_code)]
pub mod prefetch;
#[forbid(unsafe_code)]
pub mod slot;
#[forbid(unsafe_code)]
mod sync_load;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[forbid(unsafe_code)]
pub mod web;

#[cfg(test)]
#[forbid(unsafe_code)]
mod prefetch_tests;
#[cfg(test)]
#[forbid(unsafe_code)]
mod slot_tests;
#[cfg(test)]
mod sync_tests;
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
    is_chunk_loaded_sync, manifest_chunks, prefetch, prefetch_idle, prefetch_idle_cancel,
    prefetch_idle_with, prefetch_idle_with_policy, set_idle_prefetch_policy,
    should_skip_idle_prefetch, sync_loads,
};
pub use slot::{
    DEFAULT_SPLIT_MAX_RETRIES, DEFAULT_SPLIT_SLOT_OPTIONS, SplitSlot, slot, slot_with,
};
pub use sync_load::SyncLoad;
