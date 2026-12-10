//! Single-flight dirty-generation coordinator and releasable live-cache slot for the persistent
//! Vulkan [`wgpu::PipelineCache`].
//!
//! Compiles on every non-`wasm32` target so save coalescing, lease-protected idle release,
//! lazy reopen, and shutdown joining are verified cross-platform without requiring a Vulkan GPU.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use super::{
    MAX_CACHE_BYTES, PrunePolicy, cache_file_path_in_dir, remove_file_quiet,
    write_cache_file_atomic_in_dir,
};

struct SaveState {
    dirty_gen: u64,
    flushed_gen: u64,
    active_leases: usize,
    in_flight: bool,
    spawning: bool,
    shutdown: bool,
    release_on_idle: bool,
    last_hash: Option<[u8; 32]>,
    worker: Option<JoinHandle<()>>,
}

/// Immediate action returned by [`SaveCoordinator::request_release`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReleaseAction {
    /// Cache is already clean and idle (`!in_flight`, `active_leases == 0`,
    /// `dirty_gen == flushed_gen`): drop the live handle outside locks now.
    DropNow,
    /// Unsaved compilations are waiting and no save worker is running (`release_on_idle` is now
    /// latched so the worker will release the handle on completion).
    FlushAsync,
    /// Shutdown is latched, a save worker is already in flight, or at least one compile lease is
    /// still active (`release_on_idle` is latched unless shutting down).
    Deferred,
}

/// Follow-up action returned by [`SaveCoordinator::release_lease`] when a compile lease drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeaseDropAction {
    /// Another lease is active, a save is in flight, shutdown is latched, or release was not
    /// requested.
    None,
    /// Final lease dropped while `release_on_idle` is latched and the cache is already clean:
    /// attempt to claim and drop the live handle outside locks.
    DropNow,
    /// Final lease dropped while `release_on_idle` is latched and new compilations are pending:
    /// start the async save worker so it persists them and releases on completion.
    FlushAsync,
}

/// Action returned by [`DiskCacheSlot::request_flush_or_release`] for callers to execute outside
/// `DevicePipelineCache`'s store mutex.
pub(crate) enum FlushPlan<C> {
    None,
    DropNow(C),
    FlushAsync { key: [u8; 32], coordinator: Arc<SaveCoordinator> },
}

/// Single-flight dirty-generation coordinator for asynchronous pipeline cache saves and
/// lease-protected idle handle release.
///
/// Guarantees at most one background write thread runs per device at a time, coalesces rapid
/// compiles, skips unchanged writes, defers releasing the live `wgpu::PipelineCache` handle while
/// any compile lease or save worker is active, recovers on panic/spawn failure, and joins any
/// active worker on [`Self::shutdown_and_join`] so no thread touches Vulkan after `Gpu` drops.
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
                active_leases: 0,
                in_flight: false,
                spawning: false,
                shutdown: false,
                release_on_idle: false,
                last_hash: initial_hash,
                worker: None,
            }),
            spawn_done: Condvar::new(),
        }
    }

    /// Marks that a new render pipeline was created against the device's `PipelineCache`.
    pub(crate) fn mark_dirty(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.dirty_gen = s.dirty_gen.wrapping_add(1);
    }

    /// Returns `true` when unsaved pipeline compilations are waiting and no save is in flight.
    pub(crate) fn has_pending(&self) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        !s.shutdown && !s.in_flight && s.dirty_gen != s.flushed_gen
    }

    /// Records an active compile lease against the live `PipelineCache` handle so concurrent
    /// idle/post-flush release waits until the compilation completes.
    pub(crate) fn acquire_lease(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.active_leases = s.active_leases.saturating_add(1);
    }

    /// Releases an active compile lease and returns any follow-up release/flush action once the
    /// last lease exits while `release_on_idle` is latched.
    pub(crate) fn release_lease(&self) -> LeaseDropAction {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.active_leases = s.active_leases.saturating_sub(1);
        if s.shutdown || s.in_flight || s.active_leases != 0 || !s.release_on_idle {
            return LeaseDropAction::None;
        }
        if s.dirty_gen == s.flushed_gen {
            LeaseDropAction::DropNow
        } else {
            LeaseDropAction::FlushAsync
        }
    }

    /// Updates state after a released `PipelineCache` handle is lazily reopened from disk.
    ///
    /// Resets `last_hash` to `loaded_hash` (so if the on-disk file was removed while released,
    /// the next save recreates it) and clears `release_on_idle`.
    pub(crate) fn note_reopened(&self, loaded_hash: Option<[u8; 32]>, lease: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.last_hash = loaded_hash;
        s.release_on_idle = false;
        if lease {
            s.active_leases = s.active_leases.saturating_add(1);
        }
    }

    /// Requests releasing the live `PipelineCache` handle once all dirty compilations are saved
    /// and no compile leases remain active.
    pub(crate) fn request_release(&self) -> ReleaseAction {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.shutdown {
            return ReleaseAction::Deferred;
        }
        if !s.in_flight && s.active_leases == 0 && s.dirty_gen == s.flushed_gen {
            s.release_on_idle = false;
            return ReleaseAction::DropNow;
        }
        s.release_on_idle = true;
        if !s.in_flight && s.dirty_gen != s.flushed_gen {
            ReleaseAction::FlushAsync
        } else {
            ReleaseAction::Deferred
        }
    }

    /// Atomically claims a deferred idle release when no save is in flight, no compile leases are
    /// active, and all dirty compilations have been flushed.
    pub(crate) fn try_claim_release(&self) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !s.shutdown
            && s.release_on_idle
            && !s.in_flight
            && s.active_leases == 0
            && s.dirty_gen == s.flushed_gen
        {
            s.release_on_idle = false;
            true
        } else {
            false
        }
    }

    /// Non-mutating check for whether [`Self::try_claim_release`] would currently succeed.
    pub(crate) fn is_ready_to_release(&self) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        !s.shutdown
            && s.release_on_idle
            && !s.in_flight
            && s.active_leases == 0
            && s.dirty_gen == s.flushed_gen
    }

    /// Marks unsavable dirty generations flushed when no disk cache directory is available (or disk
    /// caching is disabled) while a release is pending, returning `true` if the live handle can
    /// now be released immediately.
    pub(crate) fn discard_pending_if_releasing(&self) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.shutdown || s.in_flight || !s.release_on_idle {
            return false;
        }
        s.flushed_gen = s.dirty_gen;
        s.active_leases == 0
    }

    #[cfg(test)]
    pub(crate) fn try_begin_flush(&self) -> Option<u64> { self.begin_inner(false) }

    /// Claims the single in-flight save slot and marks a thread spawn in progress.
    pub(crate) fn try_begin_spawn(&self) -> Option<u64> { self.begin_inner(true) }

    fn begin_inner(&self, spawning: bool) -> Option<u64> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.shutdown || s.in_flight || s.dirty_gen == s.flushed_gen { return None; }
        s.in_flight = true;
        s.spawning = spawning;
        Some(s.dirty_gen)
    }

    /// Publishes the spawned save worker handle (or clears `in_flight` on spawn failure) and
    /// reaps any previously finished handle outside the mutex.
    pub(crate) fn finish_spawn(&self, worker: Option<JoinHandle<()>>) {
        let prev = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.spawning = false;
            let prev = match worker {
                Some(h) => s.worker.replace(h),
                None => { s.in_flight = false; None }
            };
            self.spawn_done.notify_all();
            prev
        };
        if let Some(h) = prev { h.join().ok(); }
    }

    /// Returns `true` once shutdown has been requested (device evicted or dropping).
    pub(crate) fn is_shutdown(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).shutdown
    }

    /// Non-blocking shutdown latch (safe inside `set_device_lost_callback`).
    pub(crate) fn mark_shutdown(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).shutdown = true;
    }

    /// Latches shutdown, waits for any in-progress spawn to publish its handle, and joins the
    /// active save worker outside the mutex so no thread touches Vulkan past teardown.
    pub(crate) fn shutdown_and_join(&self) {
        let worker = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.shutdown = true;
            while s.spawning { s = self.spawn_done.wait(s).unwrap_or_else(|e| e.into_inner()); }
            s.worker.take()
        };
        if let Some(h) = worker { h.join().ok(); }
    }

    /// Returns `true` when `payload_hash` differs from the last loaded or saved payload hash.
    pub(crate) fn should_write(&self, payload_hash: &[u8; 32]) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).last_hash != Some(*payload_hash)
    }

    /// Clears the recorded on-disk hash (e.g. after deleting an oversized cache file).
    pub(crate) fn clear_last_hash(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).last_hash = None;
    }

    /// Records completion of `attempted_gen` and returns a newer generation if another compile
    /// arrived while saving (unless shutting down); otherwise releases `in_flight`.
    pub(crate) fn finish_step(&self, attempted_gen: u64, persisted_hash: Option<[u8; 32]>) -> Option<u64> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.flushed_gen = attempted_gen;
        if let Some(hash) = persisted_hash { s.last_hash = Some(hash); }
        if !s.shutdown && s.dirty_gen != s.flushed_gen { Some(s.dirty_gen) } else { s.in_flight = false; None }
    }

    /// Releases `in_flight` without advancing `flushed_gen` (thread spawn failure, panic, or shutdown).
    pub(crate) fn abort_flush(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).in_flight = false;
    }
}

/// Persists `bytes` into `dir` when within [`MAX_CACHE_BYTES`] and changed; deletes any stale
/// on-disk cache file when `bytes.len() > MAX_CACHE_BYTES` so the next launch starts fresh.
pub(crate) fn sync_cache_payload(
    dir: &Path,
    key: &[u8; 32],
    bytes: &[u8],
    policy: PrunePolicy,
    coordinator: &SaveCoordinator,
) -> Option<[u8; 32]> {
    if bytes.is_empty() {
        return None;
    }
    if bytes.len() > MAX_CACHE_BYTES {
        remove_file_quiet(&cache_file_path_in_dir(dir, key));
        coordinator.clear_last_hash();
        return None;
    }
    let hash = *blake3::hash(bytes).as_bytes();
    (!coordinator.should_write(&hash)
        || write_cache_file_atomic_in_dir(dir, key, bytes, policy).is_ok())
    .then_some(hash)
}

/// Releasable live pipeline-cache slot paired with its persistence key and [`SaveCoordinator`].
///
/// Generic over `C` (`wgpu::PipelineCache` in production, a lightweight mock handle in
/// cross-platform unit tests) so lock-safe lease, release, and lazy-reopen invariants are tested
/// identically on every host OS.
pub(crate) struct DiskCacheSlot<C> {
    cache: Option<C>,
    key: [u8; 32],
    coordinator: Arc<SaveCoordinator>,
}

impl<C: Clone> DiskCacheSlot<C> {
    pub(crate) fn new(cache: C, key: [u8; 32], initial_hash: Option<[u8; 32]>) -> Self {
        Self {
            cache: Some(cache),
            key,
            coordinator: Arc::new(SaveCoordinator::new(initial_hash)),
        }
    }

    pub(crate) fn key(&self) -> [u8; 32] { self.key }

    pub(crate) fn is_live(&self) -> bool { self.cache.is_some() }

    pub(crate) fn mark_dirty(&self) {
        if self.cache.is_some() {
            self.coordinator.mark_dirty();
        }
    }

    pub(crate) fn coordinator(&self) -> Arc<SaveCoordinator> { Arc::clone(&self.coordinator) }

    /// Borrows the live handle for a scoped compile lease if currently resident, incrementing
    /// `active_leases` atomically while the caller holds `DevicePipelineCache`'s store mutex.
    pub(crate) fn try_borrow_for_lease(&self) -> Option<(C, Arc<SaveCoordinator>)> {
        let pc = self.cache.as_ref()?.clone();
        self.coordinator.acquire_lease();
        Some((pc, Arc::clone(&self.coordinator)))
    }

    /// Borrows a detached clone of the live handle (for snapshots or public `pipeline_cache()`
    /// callers) if currently resident.
    pub(crate) fn try_borrow_detached(&self) -> Option<C> {
        self.cache.as_ref().cloned()
    }

    /// Installs a freshly reopened handle created outside locks (or returns the winning handle if
    /// another thread reopened concurrently, returning the redundant `fresh` handle to drop
    /// outside locks).
    pub(crate) fn install_reopened(
        &mut self,
        fresh: C,
        loaded_hash: Option<[u8; 32]>,
        lease: bool,
    ) -> (C, Option<C>, Arc<SaveCoordinator>) {
        if let Some(existing) = &self.cache {
            if lease {
                self.coordinator.acquire_lease();
            }
            return (existing.clone(), Some(fresh), Arc::clone(&self.coordinator));
        }
        self.coordinator.note_reopened(loaded_hash, lease);
        self.cache = Some(fresh.clone());
        (fresh, None, Arc::clone(&self.coordinator))
    }

    /// Takes the live handle to drop outside locks if a deferred idle release is now claimable.
    pub(crate) fn take_if_idle(&mut self) -> Option<C> {
        if self.cache.is_none() {
            return None;
        }
        self.coordinator.try_claim_release().then(|| self.cache.take()).flatten()
    }

    /// Computes the next flush/release action under the store mutex without performing I/O or
    /// dropping GPU handles inside the lock.
    pub(crate) fn request_flush_or_release(&mut self, release: bool) -> FlushPlan<C> {
        if self.cache.is_none() {
            return FlushPlan::None;
        }
        if release {
            match self.coordinator.request_release() {
                ReleaseAction::DropNow => self.cache.take().map_or(FlushPlan::None, FlushPlan::DropNow),
                ReleaseAction::FlushAsync => {
                    FlushPlan::FlushAsync { key: self.key, coordinator: Arc::clone(&self.coordinator) }
                }
                ReleaseAction::Deferred => FlushPlan::None,
            }
        } else if self.coordinator.has_pending() {
            FlushPlan::FlushAsync { key: self.key, coordinator: Arc::clone(&self.coordinator) }
        } else {
            FlushPlan::None
        }
    }
}

struct FlushGuard {
    coordinator: Arc<SaveCoordinator>,
    armed: bool,
}

impl Drop for FlushGuard {
    fn drop(&mut self) {
        if self.armed { self.coordinator.abort_flush(); }
    }
}

/// Spawns a single background save worker when new pipelines were compiled and `dir` is available.
///
/// `snapshot` retrieves a fresh serialized payload via a weak device-cache reference so no strong
/// GPU handles are held across I/O; `on_idle` runs once the worker drains all pending generations
/// (or immediately when no flush is needed and a release is ready) so the live `PipelineCache`
/// handle is dropped off the UI thread.
pub(crate) fn spawn_flush_worker(
    dir: Option<PathBuf>,
    key: [u8; 32],
    policy: PrunePolicy,
    coordinator: Arc<SaveCoordinator>,
    snapshot: impl Fn() -> Option<Vec<u8>> + Send + 'static,
    on_idle: impl Fn() + Send + 'static,
) {
    let Some(dir) = dir else {
        if coordinator.discard_pending_if_releasing() {
            on_idle();
        }
        return;
    };
    if !coordinator.has_pending() {
        if coordinator.is_ready_to_release() {
            on_idle();
        }
        return;
    }
    let Some(first_gen) = coordinator.try_begin_spawn() else {
        if coordinator.is_ready_to_release() {
            on_idle();
        }
        return;
    };
    let thread_coord = Arc::clone(&coordinator);
    let spawn = std::thread::Builder::new().name("rune-vk-cache-save".into()).spawn(move || {
        let coordinator = thread_coord;
        let mut guard = FlushGuard { coordinator: Arc::clone(&coordinator), armed: true };
        let mut current = Some(first_gen);
        while let Some(gen_id) = current {
            if coordinator.is_shutdown() { return; }
            let Some(bytes) = snapshot() else {
                current = coordinator.finish_step(gen_id, None);
                continue;
            };
            if coordinator.is_shutdown() { return; }
            let persisted = sync_cache_payload(&dir, &key, &bytes, policy, &coordinator);
            current = coordinator.finish_step(gen_id, persisted);
        }
        guard.armed = false;
        if !coordinator.is_shutdown() {
            on_idle();
        }
    });
    coordinator.finish_spawn(spawn.ok());
}