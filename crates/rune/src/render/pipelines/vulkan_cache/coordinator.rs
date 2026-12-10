//! Explicit state machines for the per-device `wgpu::PipelineCache` handle lifecycle
//! ([`CacheHandleState`]) and single-flight asynchronous disk persistence ([`SaveCoordinator`]).

use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;

use super::SyncOutcome;

/// Explicit lifecycle state of a per-device `wgpu::PipelineCache` handle.
///
/// Generic over `T` (instantiated with `wgpu::PipelineCache` at runtime) so every transition is
/// exhaustively unit-tested cross-platform without requiring a Vulkan adapter.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CacheHandleState<T> {
    /// Driver handle is live and ready for pipeline compilations or `get_data()` snapshots.
    Open(T),
    /// Driver handle was dropped after flushing to release driver memory (on `give_back()` or
    /// `clear_for_park()`); the next pipeline compile reopens it lazily from `vk-*.bin`.
    Released,
}

/// Input events for [`step_cache_handle`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CacheHandleEvent<T> {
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
pub(crate) enum CacheHandleEffect<T> {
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
pub(crate) fn step_cache_handle<T: Clone>(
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

/// Outcome of requesting a handle release on [`SaveCoordinator`] at rest/park time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReleaseDecision {
    /// Clean, idle, and unpinned: drop `CacheHandleState::Open` immediately outside the store mutex.
    ReleaseNow,
    /// Dirty, idle, and unpinned: flush asynchronously using the atomically captured `ticket`.
    FlushThenRelease { ticket: u64 },
    /// Save is already spawning or running: deferred release armed on the in-flight worker.
    DeferredToInFlightSave,
    /// An active internal compile borrow or long-lived external clone pins the handle open.
    Pinned,
    /// Device is shutting down: eviction owns teardown.
    ShuttingDown,
}

/// Outcome of claiming the single-flight save slot via [`SaveCoordinator::try_begin_spawn_for`].
pub(crate) enum BeginSpawn {
    /// Claimed the single-flight slot; join `prev_worker` (if any) outside the mutex BEFORE
    /// spawning the new worker or calling [`SaveCoordinator::finish_spawn`], so
    /// [`SaveCoordinator::shutdown_and_join`] waits until `prev_worker` has fully exited.
    Spawn { gen_id: u64, prev_worker: Option<JoinHandle<()>> },
    /// Already clean, idle, and unpinned while a still-current `release_ticket` was requested;
    /// caller may release immediately using this ticket.
    AlreadyCleanRelease(u64),
    /// Shutting down, clean without release request, or another save is already in flight
    /// (deferred release was armed on that save if `release_ticket` was still current).
    Skip,
}

/// Outcome of completing one save iteration via [`SaveCoordinator::finish_step_with_release`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FinishStep {
    /// Another compilation arrived while saving; loop again for this newer generation.
    Continue(u64),
    /// Save drained cleanly (or failed / shutdown latched); if `release_ticket` is `Some(ticket)`,
    /// the caller should attempt to drop the `wgpu::PipelineCache` handle for `ticket`.
    Done { release_ticket: Option<u64> },
}

/// Follow-up action returned by [`SaveCoordinator::finish_spawn`] when a fast worker completed
/// before `finish_spawn` published its handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FinishSpawnAction {
    /// Nothing further required on the spawning thread.
    Done,
    /// Fast worker finished cleanly and an armed deferred-release ticket is still current.
    Release(u64),
    /// Fast worker finished cleanly, and a newer `mark_dirty()` arrived before `finish_spawn`;
    /// loop to spawn a follow-up flush (carrying any still-current deferred-release ticket).
    Respawn { release_ticket: Option<u64> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpawningWorker {
    Running,
    FinishedOk,
    AbortedOrFailed,
}

enum SavePhase {
    /// No save worker is active; `last_worker` retains any just-finished handle so the next spawn
    /// or `shutdown_and_join` can join it cleanly.
    Idle { last_worker: Option<JoinHandle<()>> },
    /// Caller claimed the single-flight slot and is joining any prior worker / spawning the next
    /// worker thread. No `prev_worker` is stored here because the spawner joins it before
    /// `finish_spawn` clears `Spawning`.
    Spawning { release_when_idle: Option<u64>, worker: SpawningWorker },
    /// Save worker is actively running (or `worker: None` in synchronous unit tests).
    Running { worker: Option<JoinHandle<()>>, release_when_idle: Option<u64> },
    /// Teardown requested (device evicted or dropping). No new flushes may start.
    Shutdown { spawning: bool, worker: Option<JoinHandle<()>> },
}

struct SaveState {
    dirty_gen: u64,
    flushed_gen: u64,
    /// Monotonic counter bumped on every borrow, external pin, dirty mark, or reopen so a
    /// deferred release ticket cannot drop a handle that became active again.
    activity_gen: u64,
    /// Monotonic counter bumped whenever the on-disk cache file is written or deleted, so a
    /// delayed concurrent reopen cannot install an older `vk-*.bin` over a newer save.
    reopen_gen: u64,
    /// Active internal `PipelineCacheGuard` borrows currently compiling render pipelines.
    active_borrows: usize,
    /// Set when `Gpu::pipeline_cache()` or `Frame::pipeline_cache()` hands out a long-lived
    /// clone; prevents `give_back` from detaching the store's handle while external owners retain it.
    pinned_external: bool,
    last_hash: Option<[u8; 32]>,
    phase: SavePhase,
}

/// Single-flight dirty-generation coordinator for asynchronous pipeline cache saves.
///
/// Guarantees at most one background write thread runs per device at a time, coalesces rapid
/// compiles, skips unchanged writes, recovers on panic/spawn/I/O failure, coordinates deferred
/// handle release after flushing, and joins any active worker on [`Self::shutdown_and_join`] so
/// no thread touches Vulkan after `Gpu` drops.
pub(crate) struct SaveCoordinator {
    state: Mutex<SaveState>,
    spawn_done: Condvar,
}

impl SaveCoordinator {
    pub(crate) fn new(initial_hash: Option<[u8; 32]>) -> Self {
        Self {
            state: Mutex::new(SaveState {
                dirty_gen: 0,
                flushed_gen: 0,
                activity_gen: 0,
                reopen_gen: 0,
                active_borrows: 0,
                pinned_external: false,
                last_hash: initial_hash,
                phase: SavePhase::Idle { last_worker: None },
            }),
            spawn_done: Condvar::new(),
        }
    }

    fn cancel_release(phase: &mut SavePhase) {
        match phase {
            SavePhase::Spawning { release_when_idle, .. }
            | SavePhase::Running { release_when_idle, .. } => *release_when_idle = None,
            SavePhase::Idle { .. } | SavePhase::Shutdown { .. } => {}
        }
    }

    fn is_unpinned(s: &SaveState) -> bool {
        !s.pinned_external && s.active_borrows == 0
    }

    /// Returns the current on-disk persistence generation for stale-reopen detection.
    pub(crate) fn reopen_gen(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).reopen_gen
    }

    /// Marks that a new render pipeline was created against the device's `PipelineCache`.
    pub(crate) fn mark_dirty(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.dirty_gen = s.dirty_gen.wrapping_add(1);
        s.activity_gen = s.activity_gen.wrapping_add(1);
        Self::cancel_release(&mut s.phase);
    }

    /// Records an active internal `PipelineCacheGuard` compile borrow, preventing release until
    /// [`Self::end_borrow`] runs and cancelling any armed deferred release.
    pub(crate) fn begin_borrow(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.active_borrows += 1;
        s.activity_gen = s.activity_gen.wrapping_add(1);
        Self::cancel_release(&mut s.phase);
    }

    /// Ends an internal `PipelineCacheGuard` compile borrow.
    pub(crate) fn end_borrow(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.active_borrows = s.active_borrows.saturating_sub(1);
    }

    /// Pins the handle open after handing out a long-lived external clone (`Gpu::pipeline_cache`
    /// or `Frame::pipeline_cache`).
    pub(crate) fn pin_external(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.pinned_external = true;
        s.activity_gen = s.activity_gen.wrapping_add(1);
        Self::cancel_release(&mut s.phase);
    }

    /// Records that a released handle was reopened from disk (`loaded_hash` is `None` if the
    /// on-disk file was absent or invalid, clearing `last_hash` when still on `expected_reopen_gen`
    /// so the next save writes it back) and starts the caller's borrow or external pin.
    pub(crate) fn note_reopened(
        &self,
        loaded_hash: Option<[u8; 32]>,
        expected_reopen_gen: u64,
        external: bool,
    ) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if external {
            s.pinned_external = true;
        } else {
            s.active_borrows += 1;
        }
        s.activity_gen = s.activity_gen.wrapping_add(1);
        Self::cancel_release(&mut s.phase);
        if loaded_hash.is_none()
            && s.dirty_gen == s.flushed_gen
            && s.reopen_gen == expected_reopen_gen
        {
            s.last_hash = None;
        }
    }

    /// Returns `true` when unsaved pipeline compilations are waiting and no save is in flight.
    pub(crate) fn has_pending(&self) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        matches!(s.phase, SavePhase::Idle { .. }) && s.dirty_gen != s.flushed_gen
    }

    /// Atomically decides whether `release_disk_cache()` can drop `wgpu::PipelineCache`
    /// immediately, must flush dirty pipelines using the captured `ticket`, should arm deferred
    /// release on an in-flight save, or must keep the handle pinned.
    pub(crate) fn request_release(&self) -> ReleaseDecision {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(s.phase, SavePhase::Shutdown { .. }) {
            return ReleaseDecision::ShuttingDown;
        }
        if !Self::is_unpinned(&s) {
            return ReleaseDecision::Pinned;
        }
        let clean = s.dirty_gen == s.flushed_gen;
        let ticket = s.activity_gen;
        match &mut s.phase {
            SavePhase::Idle { .. } => {
                if clean {
                    ReleaseDecision::ReleaseNow
                } else {
                    ReleaseDecision::FlushThenRelease { ticket }
                }
            }
            SavePhase::Spawning { release_when_idle, worker } => match *worker {
                SpawningWorker::FinishedOk if clean => ReleaseDecision::ReleaseNow,
                SpawningWorker::Running | SpawningWorker::FinishedOk => {
                    *release_when_idle = Some(ticket);
                    ReleaseDecision::DeferredToInFlightSave
                }
                SpawningWorker::AbortedOrFailed => ReleaseDecision::DeferredToInFlightSave,
            },
            SavePhase::Running { release_when_idle, .. } => {
                *release_when_idle = Some(ticket);
                ReleaseDecision::DeferredToInFlightSave
            }
            SavePhase::Shutdown { .. } => ReleaseDecision::ShuttingDown,
        }
    }

    /// Returns `true` if the coordinator is still idle, clean, unpinned, and untouched since
    /// `ticket` was issued, so dropping `CacheHandleState::Open` cannot race a new compile.
    pub(crate) fn can_release_for_ticket(&self, ticket: u64) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let idle = matches!(
            s.phase,
            SavePhase::Idle { .. }
                | SavePhase::Spawning { worker: SpawningWorker::FinishedOk, .. }
        );
        idle && Self::is_unpinned(&s) && s.dirty_gen == s.flushed_gen && s.activity_gen == ticket
    }

    /// Advances `flushed_gen = dirty_gen` when disk persistence is unavailable (e.g.
    /// `platform_cache_dir()` is `None`) and `ticket` is still current, idle, and unpinned, so
    /// `give_back()` can release the driver handle cleanly instead of keeping it dirty forever.
    pub(crate) fn clear_unpersistable_dirty(&self, ticket: u64) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(s.phase, SavePhase::Idle { .. })
            || !Self::is_unpinned(&s)
            || s.activity_gen != ticket
        {
            return false;
        }
        s.flushed_gen = s.dirty_gen;
        true
    }

    #[cfg(test)]
    pub(crate) fn try_begin_flush(&self) -> Option<u64> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.dirty_gen == s.flushed_gen {
            return None;
        }
        let SavePhase::Idle { last_worker } = &mut s.phase else { return None };
        let worker = last_worker.take();
        s.phase = SavePhase::Running { worker, release_when_idle: None };
        Some(s.dirty_gen)
    }

    #[cfg(test)]
    pub(crate) fn try_begin_spawn(&self) -> Option<u64> {
        match self.try_begin_spawn_for(None) {
            BeginSpawn::Spawn { gen_id, prev_worker } => {
                if let Some(prev) = prev_worker {
                    prev.join().ok();
                }
                Some(gen_id)
            }
            BeginSpawn::AlreadyCleanRelease(_) | BeginSpawn::Skip => None,
        }
    }

    /// Claims the single in-flight save slot and marks a thread spawn in progress. Any previously
    /// finished worker handle is returned in [`BeginSpawn::Spawn::prev_worker`] for the caller to
    /// join outside the mutex BEFORE calling [`Self::finish_spawn`].
    pub(crate) fn try_begin_spawn_for(&self, release_ticket: Option<u64>) -> BeginSpawn {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let clean = s.dirty_gen == s.flushed_gen;
        let gen_id = s.dirty_gen;
        let effective_release =
            release_ticket.filter(|&t| Self::is_unpinned(&s) && t == s.activity_gen);
        match &mut s.phase {
            SavePhase::Shutdown { .. } => BeginSpawn::Skip,
            SavePhase::Spawning { release_when_idle: slot, worker } => {
                if let Some(ticket) = effective_release {
                    match *worker {
                        SpawningWorker::FinishedOk if clean => {
                            return BeginSpawn::AlreadyCleanRelease(ticket);
                        }
                        SpawningWorker::Running | SpawningWorker::FinishedOk => {
                            *slot = Some(ticket);
                        }
                        SpawningWorker::AbortedOrFailed => {}
                    }
                }
                BeginSpawn::Skip
            }
            SavePhase::Running { release_when_idle: slot, .. } => {
                if let Some(ticket) = effective_release {
                    *slot = Some(ticket);
                }
                BeginSpawn::Skip
            }
            SavePhase::Idle { last_worker } => {
                if clean {
                    return match effective_release {
                        Some(ticket) => BeginSpawn::AlreadyCleanRelease(ticket),
                        None => BeginSpawn::Skip,
                    };
                }
                let prev_worker = last_worker.take();
                s.phase = SavePhase::Spawning {
                    release_when_idle: effective_release,
                    worker: SpawningWorker::Running,
                };
                BeginSpawn::Spawn { gen_id, prev_worker }
            }
        }
    }

    /// Publishes the spawned save worker handle (or restores `Idle` on spawn failure) and signals
    /// any follow-up release/respawn if a fast worker already finished before `finish_spawn`.
    pub(crate) fn finish_spawn(&self, worker: Option<JoinHandle<()>>) -> FinishSpawnAction {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let clean = s.dirty_gen == s.flushed_gen;
        let unpinned = Self::is_unpinned(&s);
        let activity_gen = s.activity_gen;
        let action = match std::mem::replace(&mut s.phase, SavePhase::Idle { last_worker: None }) {
            SavePhase::Spawning { release_when_idle, worker: outcome } => match worker {
                Some(h) => match outcome {
                    SpawningWorker::Running => {
                        s.phase = SavePhase::Running { worker: Some(h), release_when_idle };
                        FinishSpawnAction::Done
                    }
                    SpawningWorker::FinishedOk => {
                        s.phase = SavePhase::Idle { last_worker: Some(h) };
                        let eligible =
                            release_when_idle.filter(|&t| unpinned && t == activity_gen);
                        if !clean {
                            FinishSpawnAction::Respawn { release_ticket: eligible }
                        } else if let Some(ticket) = eligible {
                            FinishSpawnAction::Release(ticket)
                        } else {
                            FinishSpawnAction::Done
                        }
                    }
                    SpawningWorker::AbortedOrFailed => {
                        s.phase = SavePhase::Idle { last_worker: Some(h) };
                        FinishSpawnAction::Done
                    }
                },
                None => {
                    s.phase = SavePhase::Idle { last_worker: None };
                    FinishSpawnAction::Done
                }
            },
            SavePhase::Shutdown { worker: existing, .. } => {
                s.phase = SavePhase::Shutdown { spawning: false, worker: worker.or(existing) };
                FinishSpawnAction::Done
            }
            other => {
                s.phase = other;
                FinishSpawnAction::Done
            }
        };
        self.spawn_done.notify_all();
        action
    }

    /// Returns `true` once shutdown has been requested (device evicted or dropping).
    pub(crate) fn is_shutdown(&self) -> bool {
        matches!(self.state.lock().unwrap_or_else(|e| e.into_inner()).phase, SavePhase::Shutdown { .. })
    }

    fn latch_shutdown(s: &mut SaveState) {
        s.phase = match std::mem::replace(&mut s.phase, SavePhase::Idle { last_worker: None }) {
            SavePhase::Idle { last_worker } => {
                SavePhase::Shutdown { spawning: false, worker: last_worker }
            }
            SavePhase::Spawning { .. } => SavePhase::Shutdown { spawning: true, worker: None },
            SavePhase::Running { worker, .. } => SavePhase::Shutdown { spawning: false, worker },
            shutdown @ SavePhase::Shutdown { .. } => shutdown,
        };
    }

    /// Non-blocking shutdown latch (safe inside `set_device_lost_callback`).
    pub(crate) fn mark_shutdown(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Self::latch_shutdown(&mut s);
    }

    /// Latches shutdown, waits for any in-progress spawn (including `prev_worker` join) to publish
    /// its handle, and joins the active save worker outside the mutex so no thread touches Vulkan
    /// past teardown.
    pub(crate) fn shutdown_and_join(&self) {
        let worker = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            Self::latch_shutdown(&mut s);
            while matches!(s.phase, SavePhase::Shutdown { spawning: true, .. }) {
                s = self.spawn_done.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            match &mut s.phase {
                SavePhase::Shutdown { worker, .. } => worker.take(),
                _ => None,
            }
        };
        if let Some(h) = worker {
            h.join().ok();
        }
    }

    /// Returns `true` when `payload_hash` differs from the last loaded or saved payload hash.
    pub(crate) fn should_write(&self, payload_hash: &[u8; 32]) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).last_hash != Some(*payload_hash)
    }

    /// Clears the recorded on-disk hash and advances `reopen_gen` (e.g. after deleting an
    /// oversized cache file).
    pub(crate) fn clear_last_hash(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.last_hash = None;
        s.reopen_gen = s.reopen_gen.wrapping_add(1);
    }

    /// Records completion of `attempted_gen` and either returns a newer generation to save or
    /// finishes the flush (optionally emitting a verified deferred-release ticket).
    ///
    /// On [`SyncOutcome::Failed`], `flushed_gen` is NOT advanced and no release ticket is emitted
    /// so dirty pipelines remain retryable and are not dropped without persisting.
    pub(crate) fn finish_step_with_release(
        &self,
        attempted_gen: u64,
        outcome: SyncOutcome,
    ) -> FinishStep {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match outcome {
            SyncOutcome::Persisted { hash, wrote_disk } => {
                s.flushed_gen = attempted_gen;
                s.last_hash = Some(hash);
                if wrote_disk {
                    s.reopen_gen = s.reopen_gen.wrapping_add(1);
                }
            }
            SyncOutcome::Cleared => {
                s.flushed_gen = attempted_gen;
            }
            SyncOutcome::Failed => {
                s.phase =
                    match std::mem::replace(&mut s.phase, SavePhase::Idle { last_worker: None }) {
                        SavePhase::Running { worker, .. } => SavePhase::Idle { last_worker: worker },
                        SavePhase::Spawning { .. } => SavePhase::Spawning {
                            release_when_idle: None,
                            worker: SpawningWorker::AbortedOrFailed,
                        },
                        other => other,
                    };
                return FinishStep::Done { release_ticket: None };
            }
        }
        if matches!(s.phase, SavePhase::Shutdown { .. }) {
            return FinishStep::Done { release_ticket: None };
        }
        if s.dirty_gen != s.flushed_gen {
            return FinishStep::Continue(s.dirty_gen);
        }
        let unpinned = Self::is_unpinned(&s);
        let activity_gen = s.activity_gen;
        let release_ticket =
            match std::mem::replace(&mut s.phase, SavePhase::Idle { last_worker: None }) {
                SavePhase::Running { worker, release_when_idle } => {
                    s.phase = SavePhase::Idle { last_worker: worker };
                    release_when_idle.filter(|&t| unpinned && t == activity_gen)
                }
                SavePhase::Spawning { release_when_idle, .. } => {
                    let ticket = release_when_idle.filter(|&t| unpinned && t == activity_gen);
                    s.phase = SavePhase::Spawning {
                        release_when_idle: None,
                        worker: SpawningWorker::FinishedOk,
                    };
                    ticket
                }
                other => {
                    s.phase = other;
                    None
                }
            };
        FinishStep::Done { release_ticket }
    }

    /// Test helper returning `Some(next_gen)` when another save iteration is required.
    #[cfg(test)]
    pub(crate) fn finish_step(
        &self,
        attempted_gen: u64,
        persisted_hash: Option<[u8; 32]>,
    ) -> Option<u64> {
        let outcome = match persisted_hash {
            Some(hash) => SyncOutcome::Persisted { hash, wrote_disk: true },
            None => SyncOutcome::Cleared,
        };
        match self.finish_step_with_release(attempted_gen, outcome) {
            FinishStep::Continue(next) => Some(next),
            FinishStep::Done { .. } => None,
        }
    }

    /// Releases the in-flight slot without advancing `flushed_gen` (panic or shutdown abort).
    pub(crate) fn abort_flush(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.phase = match std::mem::replace(&mut s.phase, SavePhase::Idle { last_worker: None }) {
            SavePhase::Running { worker, .. } => SavePhase::Idle { last_worker: worker },
            SavePhase::Spawning { .. } => SavePhase::Spawning {
                release_when_idle: None,
                worker: SpawningWorker::AbortedOrFailed,
            },
            other => other,
        };
    }
}
