//! Pure `CacheHandleState` transition function and its event / effect enums.

/// Explicit lifecycle state of a per-device `wgpu::PipelineCache` handle.
///
/// Generic over `T` (instantiated with `wgpu::PipelineCache` at runtime) so every transition is
/// exhaustively unit-tested cross-platform without requiring a Vulkan adapter.
#[derive(Debug, PartialEq, Eq)]
pub enum CacheHandleState<T> {
    /// Driver handle is live and ready for pipeline compilations or `get_data()` snapshots.
    Open(T),
    /// Driver handle was dropped after flushing to release driver memory (on `give_back()` or
    /// `clear_for_park()`); the next pipeline compile reopens it lazily from `vk-*.bin`.
    Released,
}

/// Input events for [`step_cache_handle`].
#[derive(Debug, PartialEq, Eq)]
pub enum CacheHandleEvent<T> {
    /// Caller wants the handle to compile a pipeline or clone externally.
    Acquire,
    /// Caller reopened a fresh handle outside locks after receiving [`CacheHandleEffect::Reopen`].
    /// `stale` is `true` when a newer disk save completed while the caller was reopening.
    InstallReopened { handle: T, stale: bool },
    /// Idle rest (`give_back`) or park (`clear_for_park`) requested releasing the driver handle
    /// (`can_release_now` is true only when persistence is idle, clean, and unpinned).
    Release { can_release_now: bool },
    /// Background save worker drained cleanly with a verified deferred-release ticket.
    SaveDrained,
}

/// Effects returned by [`step_cache_handle`] for the caller to execute outside any mutex.
#[derive(Debug, PartialEq, Eq)]
pub enum CacheHandleEffect<T> {
    /// Handle is open; caller uses `handle` and drops `discard` (if a race lost) outside the lock.
    Use { handle: T, discard: Option<T> },
    /// Handle is released; caller must load `vk-*.bin` and call `create_pipeline_cache` outside
    /// locks, then feed [`CacheHandleEvent::InstallReopened`].
    Reopen,
    /// Reopened handle was loaded against an older `reopen_gen` than the latest disk save while
    /// the slot stayed `Released`; drop `discard` outside the lock and re-read the newer blob.
    RetryReopen { discard: T },
    /// Handle transitioned `Open -> Released`; caller MUST drop `T` outside the mutex.
    DropOutsideLock(T),
    /// Handle stays `Open` while pending or in-flight persistence completes.
    DeferReleaseUntilSaved,
    /// Already `Released`; nothing to do.
    Noop,
}

/// Pure transition function for [`CacheHandleState`].
pub fn step_cache_handle<T: Clone>(
    state: &mut CacheHandleState<T>,
    event: CacheHandleEvent<T>,
) -> CacheHandleEffect<T> {
    match (state, event) {
        (CacheHandleState::Open(handle), CacheHandleEvent::Acquire) => {
            CacheHandleEffect::Use { handle: handle.clone(), discard: None }
        }
        (CacheHandleState::Released, CacheHandleEvent::Acquire) => CacheHandleEffect::Reopen,
        (CacheHandleState::Released, CacheHandleEvent::InstallReopened { handle, stale: true }) => {
            CacheHandleEffect::RetryReopen { discard: handle }
        }
        (slot @ CacheHandleState::Released, CacheHandleEvent::InstallReopened { handle: fresh, stale: false }) => {
            let handle = fresh.clone();
            *slot = CacheHandleState::Open(fresh);
            CacheHandleEffect::Use { handle, discard: None }
        }
        (CacheHandleState::Open(existing), CacheHandleEvent::InstallReopened { handle: redundant, .. }) => {
            CacheHandleEffect::Use { handle: existing.clone(), discard: Some(redundant) }
        }
        (slot @ CacheHandleState::Open(_), CacheHandleEvent::Release { can_release_now: true })
        | (slot @ CacheHandleState::Open(_), CacheHandleEvent::SaveDrained) => {
            match std::mem::replace(slot, CacheHandleState::Released) {
                CacheHandleState::Open(handle) => CacheHandleEffect::DropOutsideLock(handle),
                CacheHandleState::Released => unreachable!("matched Open above"),
            }
        }
        (CacheHandleState::Open(_), CacheHandleEvent::Release { can_release_now: false }) => {
            CacheHandleEffect::DeferReleaseUntilSaved
        }
        (CacheHandleState::Released, CacheHandleEvent::Release { .. } | CacheHandleEvent::SaveDrained) => {
            CacheHandleEffect::Noop
        }
    }
}
