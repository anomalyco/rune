//! Explicit state machines for the per-device `wgpu::PipelineCache` handle lifecycle
//! ([`CacheHandleState`]) and single-flight asynchronous disk persistence ([`SaveCoordinator`]).

use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;

/// Explicit lifecycle state of a per-device `wgpu::PipelineCache` handle.
///
/// Generic over `T` (instantiated with `wgpu::PipelineCache` at runtime) so every transition is
/// exhaustively unit-tested cross-platform without requiring a Vulkan adapter.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CacheHandleState<T> {
    /// Driver handle is live and ready for pipeline compilations or `get_data()` snapshots.
    Open(T),
    /// Driver handle was dropped after flushing to release driver memory (on `trim_unused()` or
    /// `give_back()`); the next pipeline compile reopens it lazily from `vk-*.bin`.
    Released,
}

/// Input events for [`step_cache_handle`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CacheHandleEvent<T> {
    /// Caller wants the handle to compile a pipeline.
    Acquire,
    /// Caller reopened a fresh handle outside locks after receiving [`CacheHandleEffect::Reopen`].
    InstallReopened(T),
    /// Trim or idle rest requested releasing the driver handle (`can_release_now` is true only
    /// when persistence is idle with no unsaved generations).
    Release { can_release_now: bool },
    /// Background save worker drained cleanly with a deferred release armed.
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
        (slot @ CacheHandleState::Released, CacheHandleEvent::InstallReopened(fresh)) => {
            let handle = fresh.clone();
            *slot = CacheHandleState::Open(fresh);
            CacheHandleEffect::Use { handle, discard: None }
        }
        (CacheHandleState::Open(existing), CacheHandleEvent::InstallReopened(redundant)) => {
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

/// Outcome of requesting a handle release on [`SaveCoordinator`] at trim/rest time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReleaseDecision {
    /// Clean and idle: drop `CacheHandleState::Open` immediately outside the store mutex.
    ReleaseNow,
    /// Dirty and idle: flush asynchronously with deferred release armed.
    FlushThenRelease,
    /// Save is already spawning or running: deferred release armed on the in-flight worker.
    DeferredToInFlightSave,
    /// Device is shutting down: eviction owns teardown.
    ShuttingDown,
}

/// Outcome of claiming the single-flight save slot via [`SaveCoordinator::try_begin_spawn_for`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BeginSpawn {
    /// Claimed the single-flight slot; spawn the save worker starting at this generation.
    Spawn(u64),
    /// Already clean and idle while `release_when_idle` was requested; caller may release
    /// immediately using this activity ticket.
    AlreadyCleanRelease(u64),
    /// Shutting down, clean without release request, or another save is already in flight
    /// (deferred release was armed on that save if `release_when_idle` was true).
    Skip,
}

/// Outcome of completing one save iteration via [`SaveCoordinator::finish_step_with_release`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FinishStep {
    /// Another compilation arrived while saving; loop again for this newer generation.
    Continue(u64),
    /// Save drained cleanly (or shutdown latched); if `release_ticket` is `Some(ticket)`, the
    /// caller should attempt to drop the `wgpu::PipelineCache` handle for `ticket`.
    Done { release_ticket: Option<u64> },
}

enum SavePhase {
    /// No save worker is active; `last_worker` retains any just-finished handle so the next spawn
    /// or `shutdown_and_join` can reap it cleanly.
    Idle { last_worker: Option<JoinHandle<()>> },
    /// Caller claimed the single-flight slot and is inside `thread::Builder::spawn`. If the child
    /// finishes before `finish_spawn` publishes its `JoinHandle`, `worker_finished` records that
    /// so `finish_spawn` transitions directly to `Idle`.
    Spawning {
        prev_worker: Option<JoinHandle<()>>,
        release_when_idle: Option<u64>,
        worker_finished: bool,
    },
    /// Save worker is actively running (or `worker: None` in synchronous unit tests).
    Running {
        worker: Option<JoinHandle<()>>,
        release_when_idle: Option<u64>,
    },
    /// Teardown requested (device evicted or dropping). No new flushes may start.
    Shutdown {
        spawning: bool,
        worker: Option<JoinHandle<()>>,
    },
}

struct SaveState {
    dirty_gen: u64,
    flushed_gen: u64,
    /// Monotonic counter bumped on every `Acquire` or `mark_dirty` so a deferred release ticket
    /// cannot drop a handle that became active again between `finish_step` and `on_release`.
    activity_gen: u64,
    last_hash: Option<[u8; 32]>,
    phase: SavePhase,
}

/// Single-flight dirty-generation coordinator for asynchronous pipeline cache saves.
///
/// Guarantees at most one background write thread runs per device at a time, coalesces rapid
/// compiles, skips unchanged writes, recovers on panic/spawn failure, coordinates deferred handle
/// release after flushing, and joins any active worker on [`Self::shutdown_and_join`] so no
/// thread touches Vulkan after `Gpu` drops.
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

    /// Marks that a new render pipeline was created against the device's `PipelineCache`.
    pub(crate) fn mark_dirty(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.dirty_gen = s.dirty_gen.wrapping_add(1);
        s.activity_gen = s.activity_gen.wrapping_add(1);
        Self::cancel_release(&mut s.phase);
    }

    /// Records that a caller acquired the open `wgpu::PipelineCache` handle, cancelling any
    /// pending deferred release so the handle stays open for the upcoming compile.
    pub(crate) fn note_acquire(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.activity_gen = s.activity_gen.wrapping_add(1);
        Self::cancel_release(&mut s.phase);
    }

    /// Records that a released handle was reopened from disk (`loaded_hash` is `None` if the
    /// on-disk file was absent or invalid, clearing `last_hash` so the next save writes it back).
    pub(crate) fn note_reopened(&self, loaded_hash: Option<[u8; 32]>) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.activity_gen = s.activity_gen.wrapping_add(1);
        Self::cancel_release(&mut s.phase);
        if loaded_hash.is_none() && s.dirty_gen == s.flushed_gen {
            s.last_hash = None;
        }
    }

    /// Returns `true` when unsaved pipeline compilations are waiting and no save is in flight.
    pub(crate) fn has_pending(&self) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        matches!(s.phase, SavePhase::Idle { .. }) && s.dirty_gen != s.flushed_gen
    }

    /// Decides whether `drop_shader_modules()` can release the `wgpu::PipelineCache` immediately,
    /// must flush dirty pipelines first, or should arm deferred release on an in-flight save.
    pub(crate) fn request_release(&self) -> ReleaseDecision {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let clean = s.dirty_gen == s.flushed_gen;
        let ticket = s.activity_gen;
        match &mut s.phase {
            SavePhase::Idle { .. } => {
                if clean {
                    ReleaseDecision::ReleaseNow
                } else {
                    ReleaseDecision::FlushThenRelease
                }
            }
            SavePhase::Spawning { release_when_idle, worker_finished, .. } => {
                if *worker_finished && clean {
                    ReleaseDecision::ReleaseNow
                } else {
                    *release_when_idle = Some(ticket);
                    ReleaseDecision::DeferredToInFlightSave
                }
            }
            SavePhase::Running { release_when_idle, .. } => {
                *release_when_idle = Some(ticket);
                ReleaseDecision::DeferredToInFlightSave
            }
            SavePhase::Shutdown { .. } => ReleaseDecision::ShuttingDown,
        }
    }

    /// Returns `true` if the coordinator is still idle, clean, and untouched since `ticket` was
    /// issued, so dropping `CacheHandleState::Open` cannot race a newly started compile.
    pub(crate) fn can_release_for_ticket(&self, ticket: u64) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let idle = matches!(
            s.phase,
            SavePhase::Idle { .. } | SavePhase::Spawning { worker_finished: true, .. }
        );
        idle && s.dirty_gen == s.flushed_gen && s.activity_gen == ticket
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
        match self.try_begin_spawn_for(false) {
            BeginSpawn::Spawn(gen_id) => Some(gen_id),
            BeginSpawn::AlreadyCleanRelease(_) | BeginSpawn::Skip => None,
        }
    }

    /// Claims the single in-flight save slot and marks a thread spawn in progress.
    pub(crate) fn try_begin_spawn_for(&self, release_when_idle: bool) -> BeginSpawn {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let clean = s.dirty_gen == s.flushed_gen;
        let gen_id = s.dirty_gen;
        let ticket = s.activity_gen;
        match &mut s.phase {
            SavePhase::Shutdown { .. } => BeginSpawn::Skip,
            SavePhase::Spawning { release_when_idle: slot, worker_finished, .. } => {
                if release_when_idle {
                    if *worker_finished && clean {
                        return BeginSpawn::AlreadyCleanRelease(ticket);
                    }
                    *slot = Some(ticket);
                }
                BeginSpawn::Skip
            }
            SavePhase::Running { release_when_idle: slot, .. } => {
                if release_when_idle {
                    *slot = Some(ticket);
                }
                BeginSpawn::Skip
            }
            SavePhase::Idle { last_worker } => {
                if clean {
                    return if release_when_idle {
                        BeginSpawn::AlreadyCleanRelease(ticket)
                    } else {
                        BeginSpawn::Skip
                    };
                }
                let prev_worker = last_worker.take();
                s.phase = SavePhase::Spawning {
                    prev_worker,
                    release_when_idle: release_when_idle.then_some(ticket),
                    worker_finished: false,
                };
                BeginSpawn::Spawn(gen_id)
            }
        }
    }

    /// Publishes the spawned save worker handle (or restores `Idle` on spawn failure) and reaps
    /// any previously finished handle outside the mutex.
    pub(crate) fn finish_spawn(&self, worker: Option<JoinHandle<()>>) {
        let prev = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let prev = match std::mem::replace(&mut s.phase, SavePhase::Idle { last_worker: None }) {
                SavePhase::Spawning { prev_worker, release_when_idle, worker_finished } => {
                    match worker {
                        Some(h) if worker_finished => {
                            s.phase = SavePhase::Idle { last_worker: Some(h) };
                            prev_worker
                        }
                        Some(h) => {
                            s.phase = SavePhase::Running { worker: Some(h), release_when_idle };
                            prev_worker
                        }
                        None => {
                            s.phase = SavePhase::Idle { last_worker: prev_worker };
                            None
                        }
                    }
                }
                SavePhase::Shutdown { worker: existing, .. } => {
                    let (next_worker, to_join) = match worker {
                        Some(h) => (Some(h), existing),
                        None => (existing, None),
                    };
                    s.phase = SavePhase::Shutdown { spawning: false, worker: next_worker };
                    to_join
                }
                other => {
                    s.phase = other;
                    None
                }
            };
            self.spawn_done.notify_all();
            prev
        };
        if let Some(h) = prev {
            h.join().ok();
        }
    }

    /// Returns `true` once shutdown has been requested (device evicted or dropping).
    pub(crate) fn is_shutdown(&self) -> bool {
        matches!(self.state.lock().unwrap_or_else(|e| e.into_inner()).phase, SavePhase::Shutdown { .. })
    }

    fn latch_shutdown(s: &mut SaveState) {
        s.phase = match std::mem::replace(&mut s.phase, SavePhase::Idle { last_worker: None }) {
            SavePhase::Idle { last_worker } => SavePhase::Shutdown { spawning: false, worker: last_worker },
            SavePhase::Spawning { prev_worker, .. } => {
                SavePhase::Shutdown { spawning: true, worker: prev_worker }
            }
            SavePhase::Running { worker, .. } => SavePhase::Shutdown { spawning: false, worker },
            shutdown @ SavePhase::Shutdown { .. } => shutdown,
        };
    }

    /// Non-blocking shutdown latch (safe inside `set_device_lost_callback`).
    pub(crate) fn mark_shutdown(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Self::latch_shutdown(&mut s);
    }

    /// Latches shutdown, waits for any in-progress spawn to publish its handle, and joins the
    /// active save worker outside the mutex so no thread touches Vulkan past teardown.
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

    /// Clears the recorded on-disk hash (e.g. after deleting an oversized cache file).
    pub(crate) fn clear_last_hash(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).last_hash = None;
    }

    /// Records completion of `attempted_gen` and either returns a newer generation to save or
    /// finishes the flush (optionally emitting a verified deferred-release ticket).
    pub(crate) fn finish_step_with_release(
        &self,
        attempted_gen: u64,
        persisted_hash: Option<[u8; 32]>,
    ) -> FinishStep {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.flushed_gen = attempted_gen;
        if let Some(hash) = persisted_hash {
            s.last_hash = Some(hash);
        }
        if matches!(s.phase, SavePhase::Shutdown { .. }) {
            return FinishStep::Done { release_ticket: None };
        }
        if s.dirty_gen != s.flushed_gen {
            return FinishStep::Continue(s.dirty_gen);
        }
        let release_ticket = match std::mem::replace(&mut s.phase, SavePhase::Idle { last_worker: None }) {
            SavePhase::Running { worker, release_when_idle } => {
                s.phase = SavePhase::Idle { last_worker: worker };
                release_when_idle.filter(|&t| t == s.activity_gen)
            }
            SavePhase::Spawning { prev_worker, release_when_idle, .. } => {
                s.phase = SavePhase::Spawning {
                    prev_worker,
                    release_when_idle: None,
                    worker_finished: true,
                };
                release_when_idle.filter(|&t| t == s.activity_gen)
            }
            other => {
                s.phase = other;
                None
            }
        };
        FinishStep::Done { release_ticket }
    }

    /// Legacy test helper returning `Some(next_gen)` when another save iteration is required.
    #[cfg(test)]
    pub(crate) fn finish_step(
        &self,
        attempted_gen: u64,
        persisted_hash: Option<[u8; 32]>,
    ) -> Option<u64> {
        match self.finish_step_with_release(attempted_gen, persisted_hash) {
            FinishStep::Continue(next) => Some(next),
            FinishStep::Done { .. } => None,
        }
    }

    /// Releases the in-flight slot without advancing `flushed_gen` (panic or shutdown abort).
    pub(crate) fn abort_flush(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.phase = match std::mem::replace(&mut s.phase, SavePhase::Idle { last_worker: None }) {
            SavePhase::Running { worker, .. } => SavePhase::Idle { last_worker: worker },
            SavePhase::Spawning { prev_worker, .. } => SavePhase::Spawning {
                prev_worker,
                release_when_idle: None,
                worker_finished: true,
            },
            other => other,
        };
    }
}