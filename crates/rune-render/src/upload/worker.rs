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

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, Weak};

#[cfg(not(target_arch = "wasm32"))]
use rune_image::{GpuImageUploader, GpuResidentSlot, GpuUploadPayload};

#[cfg(not(target_arch = "wasm32"))]
use crate::DeviceKey;
#[cfg(not(target_arch = "wasm32"))]
use crate::pipelines::cache::DeviceId;

/// Per-thread counters for image GPU work, used by tests to assert zero UI-thread image texture
/// creation, writes, or clears when images upload off-thread (#6107).
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageUploadThreadCounters {
    pub textures_created: u64,
    pub texture_writes: u64,
    pub textures_adopted: u64,
    pub gpu_copies: u64,
    pub upload_pages_visited: u64,
    pub upload_encoders_submitted: u64,
    pub ring_rotations: u64,
    pub ring_catchup_bytes: u64,
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static THREAD_COUNTERS: std::cell::Cell<ImageUploadThreadCounters> =
        const { std::cell::Cell::new(ImageUploadThreadCounters {
            textures_created: 0,
            texture_writes: 0,
            textures_adopted: 0,
            gpu_copies: 0,
            upload_pages_visited: 0,
            upload_encoders_submitted: 0,
            ring_rotations: 0,
            ring_catchup_bytes: 0,
        }) };
}

/// Returns and resets the calling thread's image GPU work counters.
#[cfg(any(test, feature = "test-hooks"))]
pub fn take_image_upload_thread_counters() -> ImageUploadThreadCounters {
    THREAD_COUNTERS.with(|c| c.replace(ImageUploadThreadCounters::default()))
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_texture_created() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.textures_created = v.textures_created.saturating_add(1);
        c.set(v);
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_texture_write() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.texture_writes = v.texture_writes.saturating_add(1);
        c.set(v);
    });
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[inline]
pub(crate) fn note_texture_adopted() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.textures_adopted = v.textures_adopted.saturating_add(1);
        c.set(v);
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_gpu_copy() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.gpu_copies = v.gpu_copies.saturating_add(1);
        c.set(v);
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_upload_page_visited() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.upload_pages_visited = v.upload_pages_visited.saturating_add(1);
        c.set(v);
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_ring_rotation() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.ring_rotations = v.ring_rotations.saturating_add(1);
        c.set(v);
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_ring_catchup_bytes(bytes: u64) {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.ring_catchup_bytes = v.ring_catchup_bytes.saturating_add(bytes);
        c.set(v);
    });
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
static UPLOAD_ENCODERS_SUBMITTED: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[inline]
pub(crate) fn note_upload_encoder_submitted() {
    UPLOAD_ENCODERS_SUBMITTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.upload_encoders_submitted = v.upload_encoders_submitted.saturating_add(1);
        c.set(v);
    });
}

/// Process-wide count of batched off-thread upload encoders submitted by `ImageUploadWorker`.
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub fn upload_encoders_submitted() -> u64 {
    UPLOAD_ENCODERS_SUBMITTED.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
type HalfWriteHook = Arc<dyn Fn() + Send + Sync>;

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
static HALF_WRITE_HOOKS: Mutex<Vec<((u64, rune_image::ImageId), HalfWriteHook)>> =
    Mutex::new(Vec::new());

/// Test hook: pauses the upload worker for `(device_key, image_id)` immediately after writing the
/// top half of mip 0 so tests can verify no frame ever samples a half-written texture (#6107).
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub fn install_half_write_hook(
    device_key: u64,
    image_id: rune_image::ImageId,
    hook: Arc<dyn Fn() + Send + Sync>,
) {
    let mut list = HALF_WRITE_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|&(k, _)| k != (device_key, image_id));
    list.push(((device_key, image_id), hook));
}

/// Removes a previously installed half-write pause hook for `(device_key, image_id)`.
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub fn clear_half_write_hook(device_key: u64, image_id: rune_image::ImageId) {
    let mut list = HALF_WRITE_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|&(k, _)| k != (device_key, image_id));
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub(super) fn lookup_half_write_hook(
    device_key: u64,
    image_id: rune_image::ImageId,
) -> Option<HalfWriteHook> {
    let list = HALF_WRITE_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    list.iter()
        .find(|&&(k, _)| k == (device_key, image_id))
        .map(|(_, h)| Arc::clone(h))
}

/// Completed multi-mip GPU texture published atomically by [`ImageUploadWorker`] into an image's
/// [`rune_image::GpuResidentSlot`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct UploadedImageTexture {
    pub(crate) texture: wgpu::Texture,
    pub(crate) device_key: u64,
    pub(crate) generation: u64,
    pub(crate) format: wgpu::TextureFormat,
    /// First logical image mip stored at GPU mip level 0 (`> 0` only when the image exceeds
    /// `max_texture_dimension_2d`).
    pub(crate) base_mip: u32,
    pub(crate) mip_count: u32,
    pub(crate) is_block_native: bool,
}

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "ios", target_os = "android")))]
const DEFAULT_MAX_RESIDENT_BYTES: u64 = 32 * 1024 * 1024;
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "ios", target_os = "android"))))]
const DEFAULT_MAX_RESIDENT_BYTES: u64 = 64 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const DEFAULT_MAX_RESIDENT_ENTRIES: usize = 128;
#[cfg(not(target_arch = "wasm32"))]
const MAX_UPLOAD_WORKERS: usize = 2;
#[cfg(not(target_arch = "wasm32"))]
const MAX_BATCH_JOBS: usize = 16;

#[cfg(not(target_arch = "wasm32"))]
struct ResidentRecord {
    slot: Weak<GpuResidentSlot>,
    bytes: u64,
}

#[cfg(not(target_arch = "wasm32"))]
struct WorkerState {
    closed: bool,
    active_workers: usize,
    queue: VecDeque<GpuUploadPayload>,
    gpu: Option<(wgpu::Device, wgpu::Queue)>,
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
pub(crate) fn for_device(device: &wgpu::Device, fallback_key: u64) -> Option<Arc<ImageUploadWorker>> {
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

/// Immediately evicts the off-UI-thread image upload worker registered for `device_key` (called on
/// device loss or removal so no further uploads start and dead GPU texture handles drop immediately).
#[cfg(not(target_arch = "wasm32"))]
pub fn evict_image_uploader_by_key(device_key: u64) {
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
            worker.pop_over_budget_locked(&mut st)
        };
        for slot in evicted {
            if let Some(slot) = slot.upgrade() {
                slot.evict_device(device_key);
            }
        }
    }
}

/// Evicts off-thread standalone GPU textures on `device_key` not present in `keep_slot_ptrs`
/// (called on idle rest so scrolled-off standalone textures return VRAM promptly).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn evict_unshown_for_device(device_key: u64, keep_slot_ptrs: &std::collections::HashSet<usize>) -> bool {
    let worker = WORKER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).iter()
        .find_map(|(_, w)| w.upgrade().filter(|u| u.device_key == device_key));
    let Some(worker) = worker else { return false };
    let evicted: Vec<Arc<GpuResidentSlot>> = {
        let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        let mut i = 0;
        while i < st.lru.len() {
            let keep = st.lru[i].slot.upgrade().filter(|s| keep_slot_ptrs.contains(&(Arc::as_ptr(s) as usize)));
            if keep.is_some() { i += 1; continue; }
            if let Some(old) = st.lru.remove(i) {
                st.resident_bytes = st.resident_bytes.saturating_sub(old.bytes);
                if let Some(s) = old.slot.upgrade() { out.push(s); }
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
    let _ = evict_unshown_for_device(device_key, &std::collections::HashSet::new());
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

    fn pop_over_budget_locked(&self, st: &mut WorkerState) -> Vec<Weak<GpuResidentSlot>> {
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
        while st.lru.len() > st.max_entries || st.resident_bytes > st.max_bytes {
            let Some(old) = st.lru.pop_front() else { break };
            st.resident_bytes = st.resident_bytes.saturating_sub(old.bytes);
            evicted.push(old.slot);
        }
        evicted
    }

    pub(super) fn ensure_tail(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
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
        device: &wgpu::Device,
        queue: &wgpu::Queue,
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
                st.lru.push_back(ResidentRecord { slot, bytes });
                st.resident_bytes = st.resident_bytes.saturating_add(bytes);
                self.pop_over_budget_locked(&mut st)
            }
        };
        for old in evicted {
            if let Some(old) = old.upgrade() {
                old.evict_device(self.device_key);
            }
        }
    }

    fn evict_without_join(&self) {
        self.alive.store(false, Ordering::Release);
        rune_image::unregister_gpu_uploader(self.device_key);
        self.tail_pool.clear();
        rune_image::evict_budget_device(self.device_key);
        let (pending, slots) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            st.resident_bytes = 0;
            (
                std::mem::take(&mut st.queue),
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

    fn shutdown_and_join(&self) {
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
            st.queue.push_back(payload);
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
                    std::mem::take(&mut st.queue)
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
    loop {
        batch.clear();
        {
            let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed || !worker.is_live() {
                active.release_locked(&mut st);
                return;
            }
            while batch.len() < MAX_BATCH_JOBS {
                let Some(job) = st.queue.pop_front() else {
                    break;
                };
                batch.push(job);
            }
            if batch.is_empty() {
                active.release_locked(&mut st);
                return;
            }
        }
        let device_key = worker.device_key;
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            encode::upload_batch(&worker, &device, &queue, &batch);
        }));
        if res.is_err() {
            for p in &batch {
                p.cancel(device_key);
            }
        }
    }
}

/// Owned lifetime guard for a device's off-UI-thread image upload worker.
///
/// Declared on `Gpu` ahead of `Gpu::device` (like `DevicePipelineGuard`): dropping `ImageUploadGuard`
/// unregisters the worker, cancels queued uploads, evicts all resident texture handles for this
/// device, joins every active worker task, and drops the worker's `wgpu::Device`/`wgpu::Queue`
/// clones strictly before `Gpu::device` drops.
pub struct ImageUploadGuard {
    #[cfg(not(target_arch = "wasm32"))]
    worker: Arc<ImageUploadWorker>,
}

impl ImageUploadGuard {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn register(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        device_key: DeviceKey,
        lost: Arc<AtomicBool>,
    ) -> Self {
        let device_id = DeviceId::of(device);
        let max_texture_dim = device.limits().max_texture_dimension_2d.max(1);
        rune_image::pixels::limit_side(max_texture_dim);
        let key_u64 = device_key.as_u64();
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
                queue: VecDeque::new(),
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
        for dead in pruned {
            dead.evict_without_join();
        }
        if registered {
            let uploader_weak = Arc::downgrade(&worker) as Weak<dyn GpuImageUploader>;
            rune_image::register_gpu_uploader(uploader_weak);
        }
        Self { worker }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn device_key(&self) -> u64 {
        self.worker.device_key
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn evict(&self) {
        self.worker.evict_without_join();
    }

    #[cfg(target_arch = "wasm32")]
    pub fn noop() -> Self {
        Self {}
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ImageUploadGuard {
    fn drop(&mut self) {
        self.worker.shutdown_and_join();
    }
}