//! Off-UI-thread GPU image texture creation, mip upload, and bounded residency LRU (`ImageUploadWorker`).
//!
//! On native targets where `wgpu::Device` and `wgpu::Queue` are `Send + Sync`, each live `Gpu`
//! owns an [`ImageUploadGuard`] declared ahead of `Gpu::device`. Worker tasks (spawned lazily on
//! Rune's shared `rune_core::task` pool with zero idle threads) create multi-mip GPU textures and
//! write every mip level off the UI thread, then atomically publish the finished
//! [`UploadedImageTexture`] into the image's [`rune_image::GpuResidentSlot`] so `Renderer::upload_images`
//! binds it in O(1) with zero texture creation, clearing, or pixel writes on the UI thread.

#[cfg(not(target_arch = "wasm32"))]
mod batch;
#[cfg(not(target_arch = "wasm32"))]
mod encode;
mod guard;

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, Weak};

#[cfg(not(target_arch = "wasm32"))]
use rune_image::{GpuImageUploader, GpuResidentSlot, GpuUploadPayload};

#[cfg(not(target_arch = "wasm32"))]
use crate::pipelines::cache::DeviceId;

#[cfg(not(target_arch = "wasm32"))]
pub use guard::evict_image_uploader_by_key;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use guard::{evict_stale_for_device, touch_active_for_device};
pub use guard::ImageUploadGuard;

#[cfg(any(test, feature = "test-hooks"))]
mod counters;
#[cfg(any(test, feature = "test-hooks"))]
pub use counters::{ImageUploadThreadCounters, take_image_upload_thread_counters};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub use counters::{clear_half_write_hook, install_half_write_hook, upload_encoders_submitted};
#[cfg(any(test, feature = "test-hooks"))]
pub(crate) use counters::{
    note_gpu_copy, note_ring_catchup_bytes, note_ring_rotation, note_texture_created,
    note_texture_write, note_upload_page_visited,
};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub(crate) use counters::{note_texture_adopted, note_upload_encoder_submitted, set_disabled_compression_features};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use counters::{lookup_half_write_hook, worker_disabled_compression_features};
#[cfg(all(not(any(test, feature = "test-hooks")), not(target_arch = "wasm32")))] #[inline] fn worker_disabled_compression_features(_: u64) -> rune_gpu::Features { rune_gpu::Features::empty() }

/// Completed multi-mip GPU texture published atomically by [`ImageUploadWorker`] into an image's
/// [`rune_image::GpuResidentSlot`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct UploadedImageTexture {
    pub(crate) texture: rune_gpu::Texture,
    /// Per-mip 1-level native block textures when `native_ok && !multi_mip_ok` (empty for
    /// single-texture multi-mip uploads). `texture` holds the first mip handle for consistency.
    pub(crate) per_mip: Vec<(u32, rune_gpu::Texture)>,
    pub(crate) device_key: u64,
    pub(crate) generation: u64,
    pub(crate) format: rune_gpu::TextureFormat,
    /// First logical image mip stored at GPU mip level 0 (`> 0` only when the image exceeds
    /// `max_texture_dimension_2d`).
    pub(crate) base_mip: u32,
    pub(crate) mip_count: u32,
    pub(crate) is_block_native: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl UploadedImageTexture {
    #[inline]
    pub(crate) fn is_per_mip(&self) -> bool {
        !self.per_mip.is_empty()
    }

    #[inline]
    pub(crate) fn mip_texture(&self, mip_level: u32) -> Option<(rune_gpu::Texture, u32)> {
        if self.per_mip.is_empty() {
            Some((self.texture.clone(), mip_level.checked_sub(self.base_mip)?))
        } else {
            self.per_mip.iter().find(|(lv, _)| *lv == mip_level).map(|(_, t)| (t.clone(), 0))
        }
    }
}

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "ios", target_os = "android")))]
const DEFAULT_MAX_RESIDENT_BYTES: u64 = 32 * 1024 * 1024;
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "ios", target_os = "android"))))]
const DEFAULT_MAX_RESIDENT_BYTES: u64 = 96 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const DEFAULT_MAX_RESIDENT_ENTRIES: usize = 128;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub const REST_EVICT_STALE_AGE: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(not(target_arch = "wasm32"))]
const MAX_UPLOAD_WORKERS: usize = 2;
#[cfg(not(target_arch = "wasm32"))]
const MAX_BATCH_JOBS: usize = 16;

#[cfg(not(target_arch = "wasm32"))]
struct ResidentRecord {
    slot: Weak<GpuResidentSlot>,
    bytes: u64,
    last_used: rune_core::time::Instant,
}

#[cfg(not(target_arch = "wasm32"))]
trait UploadJob {
    fn dedup_key(&self) -> (u64, Option<usize>);
    fn generation(&self) -> u64;
    fn is_alive(&self) -> bool;
    fn is_already_published(&self, device_key: u64) -> bool;
}

#[cfg(not(target_arch = "wasm32"))]
impl UploadJob for GpuUploadPayload {
    #[inline]
    fn dedup_key(&self) -> (u64, Option<usize>) { (self.source_id, self.target_tail_level) }
    #[inline]
    fn generation(&self) -> u64 { self.generation }
    #[inline]
    fn is_alive(&self) -> bool { GpuUploadPayload::is_alive(self) }
    #[inline]
    fn is_already_published(&self, device_key: u64) -> bool {
        self.target_tail_level.is_some_and(|lv| self.has_live_tail_level(device_key, lv))
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct GenEntry { latest: u64, active: usize }

/// LIFO upload queue prioritizing newest viewport requests and keeping generation tracking
/// strictly O(in_flight_jobs) by pruning entries as each job skips or completes.
#[cfg(not(target_arch = "wasm32"))]
struct UploadJobQueue<J> {
    jobs: VecDeque<J>,
    tracked: rune_core::fx::FxHashMap<(u64, Option<usize>), GenEntry>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<J> Default for UploadJobQueue<J> {
    fn default() -> Self { Self { jobs: VecDeque::new(), tracked: rune_core::fx::FxHashMap::default() } }
}

#[cfg(not(target_arch = "wasm32"))]
impl<J: UploadJob> UploadJobQueue<J> {
    fn push(&mut self, job: J) {
        let (key, generation) = (job.dedup_key(), job.generation());
        let e = self.tracked.entry(key).or_insert(GenEntry { latest: generation, active: 0 });
        e.latest = e.latest.max(generation);
        e.active += 1;
        self.jobs.push_back(job);
    }

    fn release_key(&mut self, key: (u64, Option<usize>)) {
        if let Some(e) = self.tracked.get_mut(&key) {
            e.active = e.active.saturating_sub(1);
            if e.active == 0 { self.tracked.remove(&key); }
        }
    }

    fn pop_lifo_batch(&mut self, device_key: u64, max_jobs: usize, batch: &mut Vec<J>, skipped: &mut Vec<J>) {
        while batch.len() < max_jobs {
            let Some(job) = self.jobs.pop_back() else { break };
            let (key, generation) = (job.dedup_key(), job.generation());
            let stale = !job.is_alive()
                || self.tracked.get(&key).is_some_and(|e| generation < e.latest)
                || batch.iter().any(|b| b.dedup_key() == key && b.generation() >= generation)
                || job.is_already_published(device_key);
            if stale { self.release_key(key); skipped.push(job); } else { batch.push(job); }
        }
    }

    fn finish_keys(&mut self, keys: impl IntoIterator<Item = (u64, Option<usize>)>) {
        for key in keys { self.release_key(key); }
        let cap = self.tracked.capacity();
        if cap > 64 && self.tracked.len().saturating_mul(4) < cap {
            self.tracked.shrink_to(self.tracked.len().saturating_mul(2).max(64));
        }
    }

    #[inline]
    fn is_empty(&self) -> bool { self.jobs.is_empty() }

    #[cfg(test)]
    fn tracked_len(&self) -> usize { self.tracked.len() }

    fn take_all(&mut self) -> VecDeque<J> {
        self.tracked.clear();
        std::mem::take(&mut self.jobs)
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct WorkerState {
    closed: bool,
    active_workers: usize,
    queue: UploadJobQueue<GpuUploadPayload>,
    gpu: Option<(rune_gpu::Device, rune_gpu::Queue)>,
    lru: VecDeque<ResidentRecord>,
    resident_bytes: u64,
    max_entries: usize,
    max_bytes: u64,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct ImageUploadWorker {
    device_key: u64,
    device_id: Option<DeviceId>,
    max_texture_dim: u32,
    alive: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
    tail_pool: Arc<super::tail_pool::DeviceTailPool>,
    state: Mutex<WorkerState>,
    done_cvar: Condvar,
}

#[cfg(not(target_arch = "wasm32"))]
static WORKER_REGISTRY: Mutex<Vec<(Option<DeviceId>, Weak<ImageUploadWorker>)>> = Mutex::new(Vec::new());

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn for_device(device: &rune_gpu::Device, fallback_key: u64) -> Option<Arc<ImageUploadWorker>> {
    guard::activate_pending_uploaders();
    let id = DeviceId::of(device);
    let (found, pruned) = {
        let mut reg = WORKER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let mut found = None;
        let mut pruned = Vec::new();
        reg.retain(|(entry_id, weak)| {
            let Some(worker) = weak.upgrade() else {
                return false;
            };
            if !worker.is_live() {
                worker.alive.store(false, Ordering::Release);
                pruned.push(worker);
                return false;
            }
            let matched = match (id, *entry_id) {
                (Some(a), Some(b)) => a == b,
                _ => worker.device_key == fallback_key,
            };
            if matched && found.is_none() {
                found = Some(worker);
            }
            true
        });
        (found, pruned)
    };
    for dead in pruned {
        dead.evict_without_join();
    }
    found
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
pub(super) fn evict_image_uploader_by_key_cold(device_key: u64) {
    let evicted = {
        let mut reg = WORKER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let mut evicted = Vec::new();
        reg.retain(|(_, weak)| {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            if w.device_key == device_key || !w.is_live() {
                w.alive.store(false, Ordering::Release);
                evicted.push(w);
                false
            } else {
                true
            }
        });
        evicted
    };
    for worker in evicted {
        worker.evict_without_join();
    }
}

/// Test hook: adjusts the bounded GPU residency LRU limits for `device_key` and evicts any excess.
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub fn set_resident_budget_for_test(device_key: u64, max_entries: usize, max_bytes: u64) {
    rune_core::render_used::mark_image_upload();
    guard::activate_pending_uploaders();
    let worker = {
        let reg = WORKER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        reg.iter()
            .find_map(|(_, w)| w.upgrade().filter(|u| u.device_key == device_key))
    };
    if let Some(worker) = worker {
        let evicted = {
            let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
            st.max_entries = max_entries;
            st.max_bytes = max_bytes;
            worker.pop_over_budget_locked(&mut st, false)
        };
        for slot in evicted {
            if let Some(slot) = slot.upgrade() {
                slot.evict_device(device_key);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
pub(super) fn touch_active_for_device_cold(
    device_key: u64,
    active_slot_ptrs: &std::collections::HashSet<usize>,
    now: rune_core::time::Instant,
) {
    let worker = WORKER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).iter()
        .find_map(|(_, w)| w.upgrade().filter(|u| u.device_key == device_key));
    let Some(worker) = worker else { return };
    let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
    for rec in &mut st.lru {
        if rec.slot.upgrade().is_some_and(|s| active_slot_ptrs.contains(&(Arc::as_ptr(&s) as usize))) {
            rec.last_used = now;
        }
    }
}

/// Evicts off-thread standalone GPU textures on `device_key` not present in `keep_slot_ptrs`
/// whose device-wide `last_used` timestamp is at least `min_age` old (preserving textures shown
/// in this or any sibling window sharing the device).
#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
pub(super) fn evict_stale_for_device_cold(
    device_key: u64,
    keep_slot_ptrs: &std::collections::HashSet<usize>,
    now: rune_core::time::Instant,
    min_age: std::time::Duration,
) -> bool {
    let worker = WORKER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).iter()
        .find_map(|(_, w)| w.upgrade().filter(|u| u.device_key == device_key));
    let Some(worker) = worker else { return false };
    let evicted: Vec<Arc<GpuResidentSlot>> = {
        let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        let mut i = 0;
        while i < st.lru.len() {
            let live = st.lru[i].slot.upgrade();
            if let Some(ref s) = live && keep_slot_ptrs.contains(&(Arc::as_ptr(s) as usize)) {
                st.lru[i].last_used = now;
                i += 1;
                continue;
            }
            if live.is_some() && now.saturating_duration_since(st.lru[i].last_used) < min_age {
                i += 1;
                continue;
            }
            if let Some(old) = st.lru.remove(i) {
                st.resident_bytes = st.resident_bytes.saturating_sub(old.bytes);
                if let Some(s) = live { out.push(s); }
            }
        }
        out
    };
    let dropped = !evicted.is_empty();
    for slot in evicted { slot.evict_device(device_key); }
    dropped
}

/// Test hook: evicts every currently resident off-thread GPU texture on `device_key`.
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub fn evict_all_resident(device_key: u64) {
    let _ = evict_stale_for_device(
        device_key,
        &std::collections::HashSet::new(),
        rune_core::time::now(),
        std::time::Duration::ZERO,
    );
}

#[cfg(not(target_arch = "wasm32"))]
impl ImageUploadWorker {
    #[inline]
    pub(crate) fn device_key(&self) -> u64 {
        self.device_key
    }

    #[inline]
    pub(super) fn max_texture_dim(&self) -> u32 {
        self.max_texture_dim
    }

    #[inline]
    pub(super) fn alive_weak(&self) -> Weak<AtomicBool> {
        Arc::downgrade(&self.alive)
    }

    fn pop_over_budget_locked(
        &self,
        st: &mut WorkerState,
        keep_newest: bool,
    ) -> Vec<Weak<GpuResidentSlot>> {
        let mut evicted = Vec::new();
        let mut i = 0;
        while i < st.lru.len() {
            if st.lru[i].slot.strong_count() == 0
                && let Some(dead) = st.lru.remove(i)
            {
                st.resident_bytes = st.resident_bytes.saturating_sub(dead.bytes);
            } else {
                i += 1;
            }
        }
        let min_keep = usize::from(keep_newest);
        while st.lru.len() > min_keep
            && (st.lru.len() > st.max_entries || st.resident_bytes > st.max_bytes)
        {
            let Some(old) = st.lru.pop_front() else { break };
            st.resident_bytes = st.resident_bytes.saturating_sub(old.bytes);
            evicted.push(old.slot);
        }
        evicted
    }

    pub(super) fn ensure_tail(
        &self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        payload: &GpuUploadPayload,
    ) -> bool {
        if !self.is_live() {
            return false;
        }
        self.tail_pool
            .publish_tail(device, queue, self.alive_weak(), payload)
    }

    pub(super) fn ensure_tail_level(
        &self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        payload: &GpuUploadPayload,
        level: usize,
    ) -> bool {
        if !self.is_live() {
            return false;
        }
        self.tail_pool
            .publish_tail_level(device, queue, self.alive_weak(), payload, Some(level))
    }

    pub(super) fn record_resident(&self, slot: Weak<GpuResidentSlot>, bytes: u64) {
        let budgeted = rune_image::gpu_budget_active();
        if budgeted {
            // Process-wide GPU residency budget owns LRU eviction & device-loss teardown in O(1);
            // avoid O(N) worker LRU scans when tracking thousands of heads (#6505).
            if !self.is_live()
                && let Some(old) = slot.upgrade()
            {
                old.evict_device(self.device_key);
            }
            return;
        }
        let evicted = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed || !self.is_live() {
                vec![slot]
            } else {
                st.lru.push_back(ResidentRecord {
                    slot,
                    bytes,
                    last_used: rune_core::time::now(),
                });
                st.resident_bytes = st.resident_bytes.saturating_add(bytes);
                self.pop_over_budget_locked(&mut st, true)
            }
        };
        for old in evicted {
            if let Some(old) = old.upgrade() {
                old.evict_device(self.device_key);
            }
        }
    }

    pub(super) fn evict_without_join(&self) {
        self.alive.store(false, Ordering::Release);
        rune_image::unregister_gpu_uploader(self.device_key);
        self.tail_pool.clear();
        rune_image::evict_budget_device(self.device_key);
        let (pending, slots) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            st.resident_bytes = 0;
            (
                st.queue.take_all(),
                st.lru.drain(..).map(|r| r.slot).collect::<Vec<_>>(),
            )
        };
        for payload in pending {
            payload.cancel(self.device_key);
        }
        for slot in slots {
            if let Some(slot) = slot.upgrade() {
                slot.evict_device(self.device_key);
            }
        }
    }

    pub(super) fn shutdown_and_join(&self) {
        self.evict_without_join();
        let pruned = {
            let mut reg = WORKER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            let mut pruned = Vec::new();
            reg.retain(|(entry_id, weak)| {
                let Some(w) = weak.upgrade() else {
                    return false;
                };
                let drop_entry = (self.device_id.is_some() && *entry_id == self.device_id)
                    || w.device_key == self.device_key
                    || !w.is_live();
                if drop_entry {
                    w.alive.store(false, Ordering::Release);
                    if w.device_key != self.device_key {
                        pruned.push(w);
                    }
                    false
                } else {
                    true
                }
            });
            pruned
        };
        for dead in pruned {
            dead.evict_without_join();
        }
        let dropped_gpu = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            while st.active_workers > 0 {
                st = self.done_cvar.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            st.gpu.take()
        };
        drop(dropped_gpu);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ImageUploadWorker {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        #[cfg(any(test, feature = "test-hooks"))] set_disabled_compression_features(self.device_key, rune_gpu::Features::empty());
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl GpuImageUploader for ImageUploadWorker {
    fn device_key(&self) -> u64 {
        self.device_key
    }

    fn max_texture_dim(&self) -> u32 {
        self.max_texture_dim
    }

    fn is_live(&self) -> bool {
        if self.lost.load(Ordering::Acquire) {
            self.alive.store(false, Ordering::Release);
            return false;
        }
        self.alive.load(Ordering::Acquire)
    }

    fn enqueue(&self, payload: GpuUploadPayload) -> bool {
        if !self.is_live() {
            return false;
        }
        let self_arc = {
            let reg = WORKER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            reg.iter()
                .find_map(|(_, w)| w.upgrade().filter(|u| u.device_key == self.device_key))
        };
        let Some(worker) = self_arc else {
            return false;
        };
        let spawn = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed || st.gpu.is_none() || !self.is_live() {
                return false;
            }
            st.queue.push(payload);
            let max_workers = MAX_UPLOAD_WORKERS
                .min(std::thread::available_parallelism().map_or(1, |n| n.get()))
                .max(1);
            if st.active_workers < max_workers {
                st.active_workers += 1;
                true
            } else {
                false
            }
        };
        if !spawn {
            return true;
        }
        let spawn_worker = Arc::clone(&worker);
        if rune_core::task::spawn("rune-image-gpu", move || worker_loop(spawn_worker)).is_err() {
            let orphaned = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.active_workers = st.active_workers.saturating_sub(1);
                if st.active_workers == 0 {
                    self.done_cvar.notify_all();
                    st.queue.take_all()
                } else {
                    VecDeque::new()
                }
            };
            if !orphaned.is_empty() {
                for p in orphaned {
                    p.cancel(self.device_key);
                }
                return false;
            }
            return true;
        }
        true
    }

    fn publish_tail_sync(&self, payload: &GpuUploadPayload) -> bool {
        if !self.is_live() || !payload.is_alive() {
            return false;
        }
        let gpu = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return false;
            }
            st.gpu.clone()
        };
        let Some((device, queue)) = gpu else {
            return false;
        };
        self.tail_pool
            .publish_tail(&device, &queue, self.alive_weak(), payload)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn worker_loop(worker: Arc<ImageUploadWorker>) {
    struct ActiveGuard {
        worker: Arc<ImageUploadWorker>,
        released: bool,
    }
    impl ActiveGuard {
        fn release_locked(&mut self, st: &mut WorkerState) {
            if !self.released {
                self.released = true;
                st.active_workers = st.active_workers.saturating_sub(1);
                if st.active_workers == 0 {
                    self.worker.done_cvar.notify_all();
                }
            }
        }
    }
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            if !self.released {
                self.released = true;
                let mut st = self.worker.state.lock().unwrap_or_else(|e| e.into_inner());
                st.active_workers = st.active_workers.saturating_sub(1);
                if st.active_workers == 0 {
                    self.worker.done_cvar.notify_all();
                }
            }
        }
    }
    let mut active = ActiveGuard {
        worker: Arc::clone(&worker),
        released: false,
    };
    let (device, queue) = {
        let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.closed || !worker.is_live() {
            active.release_locked(&mut st);
            return;
        }
        let Some((device, queue)) = st.gpu.clone() else {
            active.release_locked(&mut st);
            return;
        };
        (device, queue)
    };
    let mut batch: Vec<GpuUploadPayload> = Vec::with_capacity(MAX_BATCH_JOBS);
    let mut skipped: Vec<GpuUploadPayload> = Vec::new();
    let device_key = worker.device_key;
    loop {
        batch.clear();
        skipped.clear();
        let should_exit = {
            let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed || !worker.is_live() {
                active.release_locked(&mut st);
                return;
            }
            st.queue
                .pop_lifo_batch(device_key, MAX_BATCH_JOBS, &mut batch, &mut skipped);
            if batch.is_empty() && st.queue.is_empty() {
                active.release_locked(&mut st);
                true
            } else {
                false
            }
        };
        for stale in skipped.drain(..) {
            stale.cancel(device_key);
        }
        if should_exit { return; }
        if batch.is_empty() { continue; }
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            encode::upload_batch(&worker, &device, &queue, &batch);
        }));
        {
            let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
            st.queue.finish_keys(batch.iter().map(UploadJob::dedup_key));
        }
        if res.is_err() {
            for p in &batch { p.cancel(device_key); }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn create_worker_locked(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    key_u64: u64,
    lost: Arc<AtomicBool>,
) -> (Arc<ImageUploadWorker>, Vec<Arc<ImageUploadWorker>>, bool) {
    let device_id = DeviceId::of(device);
    let max_texture_dim = device.limits().max_texture_dimension_2d.max(1);
    rune_image::pixels::limit_side(max_texture_dim);
    let worker = Arc::new(ImageUploadWorker {
        device_key: key_u64,
        device_id,
        max_texture_dim,
        alive: Arc::new(AtomicBool::new(true)),
        lost,
        tail_pool: super::tail_pool::DeviceTailPool::new(key_u64, max_texture_dim),
        state: Mutex::new(WorkerState {
            closed: false,
            active_workers: 0,
            queue: UploadJobQueue::default(),
            gpu: Some((device.clone(), queue.clone())),
            lru: VecDeque::new(),
            resident_bytes: 0,
            max_entries: DEFAULT_MAX_RESIDENT_ENTRIES,
            max_bytes: DEFAULT_MAX_RESIDENT_BYTES,
        }),
        done_cvar: Condvar::new(),
    });
    let (registered, pruned) = {
        let mut reg = WORKER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let mut pruned = Vec::new();
        reg.retain(|(id, w)| {
            let Some(u) = w.upgrade() else {
                return false;
            };
            if (device_id.is_some() && *id == device_id) || !u.is_live() {
                u.alive.store(false, Ordering::Release);
                pruned.push(u);
                false
            } else {
                true
            }
        });
        if worker.lost.load(Ordering::Acquire) {
            worker.alive.store(false, Ordering::Release);
            worker.state.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
            (false, pruned)
        } else {
            reg.push((device_id, Arc::downgrade(&worker)));
            (true, pruned)
        }
    };
    (worker, pruned, registered)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn finish_worker_registration(
    uploader: Option<Weak<dyn GpuImageUploader>>,
    pruned: Vec<Arc<ImageUploadWorker>>,
) {
    for dead in pruned {
        dead.evict_without_join();
    }
    if let Some(uploader_weak) = uploader {
        rune_image::register_gpu_uploader(uploader_weak);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "worker_tests.rs"]
mod tests;