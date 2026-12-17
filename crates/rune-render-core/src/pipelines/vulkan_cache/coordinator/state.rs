//! Mutex-guarded save bookkeeping (`SaveState`) and its single-flight `SavePhase` machine.

use std::thread::JoinHandle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpawningWorker {
    Running,
    FinishedOk,
    AbortedOrFailed,
}

pub(super) enum SavePhase {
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

pub(super) struct SaveState {
    pub(super) dirty_gen: u64,
    pub(super) flushed_gen: u64,
    /// Monotonic counter bumped on every borrow, external pin, dirty mark, or reopen so a
    /// deferred release ticket cannot drop a handle that became active again.
    pub(super) activity_gen: u64,
    /// Monotonic counter bumped whenever the on-disk cache file is written or deleted, so a
    /// delayed concurrent reopen cannot install an older `vk-*.bin` over a newer save.
    pub(super) reopen_gen: u64,
    /// Active internal `PipelineCacheGuard` borrows currently compiling render pipelines.
    pub(super) active_borrows: usize,
    /// Set when `Gpu::pipeline_cache()` or `Frame::pipeline_cache()` hands out a long-lived
    /// clone; prevents `give_back` from detaching the store's handle while external owners retain it.
    pub(super) pinned_external: bool,
    pub(super) last_hash: Option<[u8; 32]>,
    pub(super) phase: SavePhase,
}
