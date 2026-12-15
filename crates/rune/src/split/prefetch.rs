//! Manifest-backed background prefetch queue and public prefetch / chunk-state queries.
//!
//! [`IdlePrefetchQueue`] is pure and platform-independent so deduplication and active/loaded
//! skipping are tested deterministically on native targets. On `wasm32`, [`prefetch`],
//! [`prefetch_idle`], [`manifest_chunks`], [`chunk_state`], and [`is_chunk_loaded`] delegate to
//! the browser bridge in [`super::web`]; on non-`wasm32` targets all code is statically linked,
//! so prefetch calls are safe no-ops.

use std::collections::{HashSet, VecDeque};

use super::loader::{ChunkState, SplitLoader};

/// Deduplicated FIFO queue of logical split chunks waiting for background idle prefetch.
///
/// Skips empty names as well as any chunk that is already [`ChunkState::Loading`] or
/// [`ChunkState::Loaded`] both when enqueued and when popped for dispatch.
#[derive(Clone, Debug, Default)]
pub struct IdlePrefetchQueue {
    pending: VecDeque<Box<str>>,
    queued: HashSet<Box<str>>,
}

impl IdlePrefetchQueue {
    /// Creates an empty prefetch queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when no chunks are queued for idle prefetch.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Returns the number of queued chunks waiting to be prefetched.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Returns `true` if `chunk` is currently queued.
    pub fn contains(&self, chunk: &str) -> bool {
        self.queued.contains(chunk)
    }

    /// Clears all pending entries from the queue.
    pub fn clear(&mut self) {
        self.pending.clear();
        self.queued.clear();
    }

    /// Enqueues `chunk` for background idle prefetch if it is non-empty, not already queued, and
    /// currently [`ChunkState::Unloaded`] in `loader`.
    ///
    /// Returns `true` iff `chunk` was added to the queue.
    pub fn enqueue(&mut self, chunk: impl Into<Box<str>>, loader: &SplitLoader) -> bool {
        let chunk = chunk.into();
        if chunk.is_empty()
            || loader.state(&chunk) != ChunkState::Unloaded
            || self.queued.contains(&chunk)
        {
            return false;
        }
        self.queued.insert(chunk.clone());
        self.pending.push_back(chunk);
        true
    }

    /// Enqueues every eligible chunk from `chunks` in order, returning how many were newly added.
    pub fn enqueue_all<I, S>(&mut self, chunks: I, loader: &SplitLoader) -> usize
    where
        I: IntoIterator<Item = S>,
        S: Into<Box<str>>,
    {
        let mut added = 0;
        for chunk in chunks {
            if self.enqueue(chunk, loader) {
                added += 1;
            }
        }
        added
    }

    /// Pops the next chunk that is still [`ChunkState::Unloaded`] in `loader`, discarding any
    /// queued entries that became [`ChunkState::Loading`] or [`ChunkState::Loaded`] in the
    /// meantime.
    pub fn pop_next(&mut self, loader: &SplitLoader) -> Option<Box<str>> {
        while let Some(chunk) = self.pending.pop_front() {
            self.queued.remove(&chunk);
            if loader.state(&chunk) == ChunkState::Unloaded {
                return Some(chunk);
            }
        }
        None
    }
}

/// Starts prefetching a single logical split chunk in the background without blocking UI rendering.
///
/// On `wasm32`, starts a single-flight background fetch and compile via `SplitLoader::prefetch`
/// when `chunk` is not already loading or loaded. Concurrent foreground calls coalesce onto the
/// in-flight prefetch. On non-`wasm32` targets, this is a safe no-op.
pub fn prefetch(chunk: &str) {
    #[cfg(target_arch = "wasm32")]
    super::web::prefetch(chunk);
    #[cfg(not(target_arch = "wasm32"))]
    let _ = chunk;
}

/// Queues every split chunk listed in the page's split manifest (`window.__runeSplitChunks()`)
/// for background prefetching, draining one chunk per browser idle slice (`requestIdleCallback`,
/// falling back to `setTimeout(..., 50)`).
///
/// On non-`wasm32` targets, this is a safe no-op.
pub fn prefetch_idle() {
    #[cfg(target_arch = "wasm32")]
    super::web::prefetch_idle();
}

/// Returns the logical chunk names declared in the browser's split manifest
/// (`window.__runeSplitChunks()`), or an empty `Vec` on non-`wasm32` targets or non-split builds.
pub fn manifest_chunks() -> Vec<Box<str>> {
    #[cfg(target_arch = "wasm32")]
    {
        super::web::manifest_chunks()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Vec::new()
    }
}

/// Returns the observable [`ChunkState`] of `chunk`.
///
/// On `wasm32`, reflects the live [`SplitLoader`] state (`Unloaded`, `Loading`, or `Loaded`).
/// On non-`wasm32` targets all code is already linked into the binary, so any non-empty chunk
/// name reports [`ChunkState::Loaded`] (and an empty name reports [`ChunkState::Unloaded`]).
pub fn chunk_state(chunk: &str) -> ChunkState {
    #[cfg(target_arch = "wasm32")]
    {
        super::web::chunk_state(chunk)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if chunk.is_empty() {
            ChunkState::Unloaded
        } else {
            ChunkState::Loaded
        }
    }
}

/// Returns `true` when `chunk` is already resident in memory and can enter without a network
/// fetch.
///
/// Equivalent to `matches!(chunk_state(chunk), ChunkState::Loaded)`.
pub fn is_chunk_loaded(chunk: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        super::web::is_chunk_loaded(chunk)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        !chunk.is_empty()
    }
}