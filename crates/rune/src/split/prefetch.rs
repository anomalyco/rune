//! Manifest-backed background prefetch queue and public prefetch / chunk-state queries.
//!
//! [`IdlePrefetchQueue`] and [`should_skip_idle_prefetch`] are pure and platform-independent so
//! deduplication, active/loaded skipping, cancellation, and Save-Data / slow-connection gating
//! are tested deterministically on native targets. On browser `wasm32-unknown-unknown`,
//! [`prefetch`], [`prefetch_idle`], [`prefetch_idle_with`], [`prefetch_idle_with_policy`],
//! [`prefetch_idle_cancel`], [`manifest_chunks`], [`chunk_state`], and [`is_chunk_loaded`]
//! delegate to [`super::web`]; on other targets all code is statically linked, so prefetch calls
//! are safe no-ops.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU8, Ordering};

use super::loader::{ChunkState, SplitLoader};

const POLICY_RESPECT_SAVE_DATA: u8 = 0;
const POLICY_ALWAYS: u8 = 1;

static IDLE_PREFETCH_POLICY: AtomicU8 = AtomicU8::new(POLICY_RESPECT_SAVE_DATA);

/// Policy controlling whether background idle prefetching respects browser Network Information
/// hints (`navigator.connection.saveData` and `effectiveType`).
///
/// Explicit [`prefetch`] calls always run regardless of this policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IdlePrefetchPolicy {
    /// Skip background idle prefetching when the browser reports `saveData: true` or a slow
    /// connection (`effectiveType` is `"2g"` or `"slow-2g"`). This is the default.
    #[default]
    RespectSaveData,
    /// Always run background idle prefetching regardless of `saveData` or `effectiveType`.
    Always,
}

/// Sets the default [`IdlePrefetchPolicy`] used by [`prefetch_idle`] and [`prefetch_idle_with`].
pub fn set_idle_prefetch_policy(policy: IdlePrefetchPolicy) {
    let raw = match policy {
        IdlePrefetchPolicy::RespectSaveData => POLICY_RESPECT_SAVE_DATA,
        IdlePrefetchPolicy::Always => POLICY_ALWAYS,
    };
    IDLE_PREFETCH_POLICY.store(raw, Ordering::Release);
}

/// Returns the current default [`IdlePrefetchPolicy`].
#[inline]
pub fn idle_prefetch_policy() -> IdlePrefetchPolicy {
    match IDLE_PREFETCH_POLICY.load(Ordering::Acquire) {
        POLICY_ALWAYS => IdlePrefetchPolicy::Always,
        _ => IdlePrefetchPolicy::RespectSaveData,
    }
}

/// Pure network-hint check deciding whether background idle prefetching should be skipped.
///
/// Returns `true` under [`IdlePrefetchPolicy::RespectSaveData`] when `save_data` is `true` or
/// `effective_type` (trimmed, ASCII case-insensitive) is `"2g"` or `"slow-2g"`. Always returns
/// `false` under [`IdlePrefetchPolicy::Always`].
pub fn should_skip_idle_prefetch(
    policy: IdlePrefetchPolicy,
    save_data: bool,
    effective_type: Option<&str>,
) -> bool {
    match policy {
        IdlePrefetchPolicy::Always => false,
        IdlePrefetchPolicy::RespectSaveData => {
            if save_data {
                return true;
            }
            effective_type.is_some_and(|raw| {
                let trimmed = raw.trim();
                trimmed.eq_ignore_ascii_case("2g") || trimmed.eq_ignore_ascii_case("slow-2g")
            })
        }
    }
}

/// Deduplicated FIFO queue of logical split chunks waiting for background idle prefetch.
///
/// Skips empty names as well as any chunk that is already [`ChunkState::Loading`] or
/// [`ChunkState::Loaded`] both when enqueued and when popped for dispatch.
#[derive(Clone, Debug, Default)]
pub struct IdlePrefetchQueue {
    pending: VecDeque<(Box<str>, IdlePrefetchPolicy)>,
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

    /// Removes `chunk` from the queue if present, preserving FIFO order of remaining entries.
    ///
    /// Returns `true` iff `chunk` was queued and removed.
    pub fn remove(&mut self, chunk: &str) -> bool {
        if !self.queued.remove(chunk) {
            return false;
        }
        if let Some(pos) = self.pending.iter().position(|(entry, _)| entry.as_ref() == chunk) {
            self.pending.remove(pos);
        }
        true
    }

    /// Enqueues `chunk` with [`IdlePrefetchPolicy::RespectSaveData`] if it is non-empty, not
    /// already queued, and currently [`ChunkState::Unloaded`] in `loader`.
    ///
    /// Returns `true` iff `chunk` was added to the queue.
    pub fn enqueue(&mut self, chunk: impl Into<Box<str>>, loader: &SplitLoader) -> bool {
        self.enqueue_with_policy(chunk, IdlePrefetchPolicy::RespectSaveData, loader)
    }

    /// Enqueues `chunk` with an explicit per-chunk [`IdlePrefetchPolicy`] if it is non-empty and
    /// currently [`ChunkState::Unloaded`] in `loader`.
    ///
    /// If `chunk` is already queued, keeps its FIFO position and promotes its stored policy to
    /// [`IdlePrefetchPolicy::Always`] only when explicitly re-enqueued with `Always` (never
    /// downgrading an existing `Always` entry or altering sibling chunks' policies).
    ///
    /// Returns `true` iff `chunk` was newly added to the queue.
    pub fn enqueue_with_policy(
        &mut self,
        chunk: impl Into<Box<str>>,
        policy: IdlePrefetchPolicy,
        loader: &SplitLoader,
    ) -> bool {
        let chunk = chunk.into();
        if chunk.is_empty() || loader.state(&chunk) != ChunkState::Unloaded {
            return false;
        }
        if self.queued.contains(&chunk) {
            if policy == IdlePrefetchPolicy::Always
                && let Some((_, existing)) = self
                    .pending
                    .iter_mut()
                    .find(|(entry, _)| entry.as_ref() == chunk.as_ref())
            {
                *existing = IdlePrefetchPolicy::Always;
            }
            return false;
        }
        self.queued.insert(chunk.clone());
        self.pending.push_back((chunk, policy));
        true
    }

    /// Enqueues every eligible chunk from `chunks` in order with
    /// [`IdlePrefetchPolicy::RespectSaveData`], returning how many were newly added.
    pub fn enqueue_all<I, S>(&mut self, chunks: I, loader: &SplitLoader) -> usize
    where
        I: IntoIterator<Item = S>,
        S: Into<Box<str>>,
    {
        self.enqueue_all_with_policy(chunks, IdlePrefetchPolicy::RespectSaveData, loader)
    }

    /// Enqueues every eligible chunk from `chunks` in order with `policy`, returning how many
    /// were newly added.
    pub fn enqueue_all_with_policy<I, S>(
        &mut self,
        chunks: I,
        policy: IdlePrefetchPolicy,
        loader: &SplitLoader,
    ) -> usize
    where
        I: IntoIterator<Item = S>,
        S: Into<Box<str>>,
    {
        let mut added = 0;
        for chunk in chunks {
            if self.enqueue_with_policy(chunk, policy, loader) {
                added += 1;
            }
        }
        added
    }

    /// Pops the next chunk that is still [`ChunkState::Unloaded`] in `loader`, discarding any
    /// queued entries that became [`ChunkState::Loading`] or [`ChunkState::Loaded`] in the
    /// meantime.
    pub fn pop_next(&mut self, loader: &SplitLoader) -> Option<Box<str>> {
        self.pop_next_with_policy(loader).map(|(chunk, _)| chunk)
    }

    /// Pops the next [`ChunkState::Unloaded`] chunk together with its per-entry
    /// [`IdlePrefetchPolicy`], discarding any entries already loading or loaded.
    pub fn pop_next_with_policy(
        &mut self,
        loader: &SplitLoader,
    ) -> Option<(Box<str>, IdlePrefetchPolicy)> {
        while let Some((chunk, policy)) = self.pending.pop_front() {
            self.queued.remove(&chunk);
            if loader.state(&chunk) == ChunkState::Unloaded {
                return Some((chunk, policy));
            }
        }
        None
    }

    /// Pops the next [`ChunkState::Unloaded`] chunk allowed under the current network hints,
    /// skipping (and discarding) queued entries whose per-entry policy fails
    /// [`should_skip_idle_prefetch`] while still allowing later [`IdlePrefetchPolicy::Always`]
    /// entries to drain.
    pub fn pop_next_eligible(
        &mut self,
        loader: &SplitLoader,
        save_data: bool,
        effective_type: Option<&str>,
    ) -> Option<Box<str>> {
        while let Some((chunk, policy)) = self.pop_next_with_policy(loader) {
            if !should_skip_idle_prefetch(policy, save_data, effective_type) {
                return Some(chunk);
            }
        }
        None
    }
}

/// Starts prefetching a single logical split chunk in the background without blocking UI rendering.
///
/// Explicit prefetch calls are unconditional and ignore [`IdlePrefetchPolicy`]. On browser
/// `wasm32-unknown-unknown`, starts a single-flight background fetch and compile via
/// `SplitLoader::prefetch` when `chunk` is not already loading or loaded. Concurrent foreground
/// calls coalesce onto the in-flight prefetch. On other targets, this is a safe no-op.
pub fn prefetch(chunk: &str) {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    super::web::prefetch(chunk);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _ = chunk;
}

/// Queues every split chunk listed in the page's split manifest (`window.__runeSplitChunks()`)
/// for background prefetching under the current [`idle_prefetch_policy`], draining one chunk per
/// browser idle slice (`requestIdleCallback`, falling back to `setTimeout(..., 50)`).
///
/// On non-browser targets, this is a safe no-op.
pub fn prefetch_idle() {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    super::web::prefetch_idle();
}

/// Queues caller-specified split `chunks` for background idle prefetching under the current
/// [`idle_prefetch_policy`].
///
/// On non-browser targets, this is a safe no-op.
pub fn prefetch_idle_with<I, S>(chunks: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    prefetch_idle_with_policy(chunks, idle_prefetch_policy());
}

/// Queues caller-specified split `chunks` for background idle prefetching under an explicit
/// [`IdlePrefetchPolicy`].
///
/// On non-browser targets, this is a safe no-op.
pub fn prefetch_idle_with_policy<I, S>(chunks: I, policy: IdlePrefetchPolicy)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    super::web::prefetch_idle_with_policy(chunks, policy);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _ = (chunks, policy);
}

/// Cancels any pending background idle prefetch timer and clears all queued chunks.
///
/// Does not abort chunks whose fetch is already in flight. On non-browser targets, this is a safe
/// no-op.
pub fn prefetch_idle_cancel() {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    super::web::prefetch_idle_cancel();
}

/// Returns the logical chunk names declared in the browser's split manifest
/// (`window.__runeSplitChunks()`), or an empty `Vec` on non-browser targets or non-split builds.
pub fn manifest_chunks() -> Vec<Box<str>> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        super::web::manifest_chunks()
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        Vec::new()
    }
}

/// Returns the observable [`ChunkState`] of `chunk`.
///
/// On browser `wasm32-unknown-unknown`, reflects the live [`SplitLoader`] state (`Unloaded`,
/// `Loading`, or `Loaded`), including chunks instantiated synchronously by an early-call stub
/// (inspect [`sync_loads`] or [`is_chunk_loaded_sync`] for provenance). On other targets all code is already linked into the binary, so any
/// non-empty chunk name reports [`ChunkState::Loaded`] (and an empty name reports
/// [`ChunkState::Unloaded`]).
pub fn chunk_state(chunk: &str) -> ChunkState {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        super::web::chunk_state(chunk)
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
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
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        super::web::is_chunk_loaded(chunk)
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        !chunk.is_empty()
    }
}

/// Returns `true` when `chunk` was brought in by a synchronous early-call fallback (`loadSync`).
///
/// Always returns `false` on non-browser targets or non-split builds.
pub fn is_chunk_loaded_sync(chunk: &str) -> bool {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        super::web::is_chunk_loaded_sync(chunk)
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let _ = chunk;
        false
    }
}

/// Returns every synchronous early-call chunk load recorded by `window.__runeSplitSyncLoads()`,
/// or an empty `Vec` on non-browser targets or non-split builds.
///
/// On browser `wasm32-unknown-unknown`, also reconciles recorded chunks into [`chunk_state`] as
/// [`ChunkState::Loaded`].
pub fn sync_loads() -> Vec<super::sync_load::SyncLoad> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        super::web::sync_loads()
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        Vec::new()
    }
}
