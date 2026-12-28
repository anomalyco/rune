//! GPU-free coordination between `rune-image` and off-UI-thread GPU upload workers in
//! `rune-render`.
//!
//! `rune-image` stays completely free of `wgpu` and GPU backend crates. Renderers/GPUs register a
//! weak [`GpuImageUploader`] keyed by their process-unique `device_key`; background upload workers
//! create textures and upload every mip level off the UI thread, then atomically publish opaque
//! [`GpuImageHandle`] / [`PublishedTail`] handles into the image's [`GpuResidentSlot`] and wake
//! subscribed windows.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

mod dispatch;
mod payload;
mod pin;

pub use dispatch::{
    GpuImageUploader, flush_pending_pre_device_tails, register_gpu_uploader,
    register_gpu_uploader_no_flush, unregister_gpu_uploader,
};
pub(crate) use dispatch::{
    BudgetTailPublish, dispatch_gpu_tail_level_for_pixels, dispatch_gpu_upload,
    dispatch_gpu_upload_for_pixels, has_live_uploader, notify_slots_unpinned, on_budget_cleared,
    publish_budget_tails_on_decode, schedule_tail_publish_or_defer,
    start_budget_heads_after_decode,
};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use dispatch::{defer_pre_device_tail, defer_rejected_tail, run_publish_tail_job};
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), not(any(test, feature = "test-hooks"))))]
pub(crate) use dispatch::has_any_live_uploader;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(test, feature = "test-hooks")))]
pub(crate) use dispatch::has_any_live_uploader_for_epoch;
#[cfg(any(test, feature = "test-hooks"))]
pub use dispatch::set_allowed_gpu_uploaders_for_test;
pub use payload::GpuUploadPayload;
pub(crate) use pin::GpuPinSet;

use crate::{BlockFormat, ColorGamut, TailPageMeta};

/// Lock-free test-scope isolation for tests that mutate the process-global
/// GPU residency budget or register GPU uploaders.
///
/// Only budget/uploader tests acquire `GLOBAL_GPU_TEST_LOCK` via `enter()`, which publishes a
/// unique non-zero epoch. Non-budget tests never acquire any lock: their `ImageCache` / `State` /
/// `ImageAtlas` instances stamp `epoch = 0`, so they never observe another parallel test's global
/// GPU budget or mock uploader and cannot deadlock even if a test leaks an `ImageCache`.
#[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub mod test_scope {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, MutexGuard};

    static GLOBAL_GPU_TEST_LOCK: Mutex<()> = Mutex::new(());
    static ACTIVE_EPOCH: AtomicU64 = AtomicU64::new(0);
    static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

    rune_core::tls::thread_local! {
        static OWNED_EPOCH: Cell<u64> = const { Cell::new(0) };
    }

    pub struct ScopeGuard {
        prev_thread_epoch: u64,
        _lock: MutexGuard<'static, ()>,
    }

    pub fn enter() -> ScopeGuard {
        let lock = GLOBAL_GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let epoch = NEXT_EPOCH.fetch_add(1, Ordering::Relaxed);
        ACTIVE_EPOCH.store(epoch, Ordering::Release);
        let prev_thread_epoch = OWNED_EPOCH.with(|c| c.replace(epoch));
        ScopeGuard { prev_thread_epoch, _lock: lock }
    }

    impl Drop for ScopeGuard {
        fn drop(&mut self) {
            OWNED_EPOCH.with(|c| c.set(self.prev_thread_epoch));
            ACTIVE_EPOCH.store(0, Ordering::Release);
            super::dispatch::on_test_scope_exit();
        }
    }

    #[inline]
    pub fn active_epoch() -> u64 {
        ACTIVE_EPOCH.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn current_thread_epoch() -> u64 {
        OWNED_EPOCH.with(Cell::get)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_epoch_active(epoch: u64) -> bool {
        epoch != 0 && ACTIVE_EPOCH.load(Ordering::Acquire) == epoch
    }
}

/// Side-length ceiling for shared shelf-atlas placement of decoded still images.
///
/// Decoded still images with `width > STANDALONE_IMAGE_THRESHOLD || height > STANDALONE_IMAGE_THRESHOLD`,
/// images explicitly warmed with [`crate::Image::warm`], and all block-compressed images receive a
/// dedicated per-image multi-mip GPU texture uploaded off the UI thread so they never share a
/// growing shelf page and never re-upload on page growth. Keeping `<= 512 px` thumbnails (such as
/// Retina `320 × 320 px` image cards) on shared shelf pages batches them into a handful of
/// instanced draw calls instead of hundreds of standalone textures and bind groups.
pub const STANDALONE_IMAGE_THRESHOLD: u32 = 512;

/// Whether a decoded still image of `w × h` pixels exceeds the small-image shelf threshold and
/// should use a standalone per-image multi-mip texture.
#[inline]
pub const fn is_standalone_size(w: u32, h: u32) -> bool {
    w > STANDALONE_IMAGE_THRESHOLD || h > STANDALONE_IMAGE_THRESHOLD
}

/// Type-erased published GPU texture handle owned by a renderer/device uploader
/// (`Arc<UploadedImageTexture>` or `Arc<UploadedTailTexture>`).
pub type GpuImageHandle = Arc<dyn Any + Send + Sync>;

/// Immutable block-compressed image metadata passed to an off-UI-thread [`GpuImageUploader`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockUploadInfo {
    pub format: BlockFormat,
    pub srgb: bool,
    pub premultiplied: bool,
    pub base_size: [u32; 2],
    pub mip_count: u32,
    pub total_block_bytes: usize,
    pub max_alloc: u64,
}

/// Metadata for a standalone per-image RGBA8 mip-level page in [`crate::pixels::ImageAtlas`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StandalonePageMeta {
    pub source_id: u64,
    pub base_size: [u32; 2],
    pub mip_level: u32,
    pub mip_count: u32,
    pub gamut: ColorGamut,
    pub generation: u64,
    pub gpu_alloc_id: u64,
    pub level_bytes: usize,
}

/// Published device-shared GPU tail placement for an image's primary `<= 64 px` tail mip.
///
/// Every window on `device_key` shares the exact same underlying fixed-size tail page texture
/// (`page_texture`) and slot rectangle `rect`. Dropping the last `Image` handle drops `lease`,
/// freeing the slot (and dropping the tail page if empty) immediately with zero CPU snapshot (#6505).
#[derive(Clone)]
pub struct PublishedTail {
    pub device_key: u64,
    pub generation: u64,
    /// Logical mip level index of this tail within the image's mip chain.
    pub level: usize,
    /// Device-unique identity of the shared fixed-size tail page.
    pub page_id: u64,
    /// Fixed dimensions `[width, height]` of the shared tail page texture.
    pub page_size: [u32; 2],
    /// Virtual pixel slot rectangle `[x, y, w, h]` within the shared tail page.
    pub rect: [u32; 4],
    /// Format metadata for this shared tail page (`Rgba8` or `Block`).
    pub meta: TailPageMeta,
    pub gamut: ColorGamut,
    /// Opaque shared GPU texture handle (`Arc<UploadedTailTexture>`).
    pub page_texture: GpuImageHandle,
    /// Owned slot reservation whose `Drop` frees `(page_id, rect)` in the device tail pool.
    pub lease: Arc<dyn Any + Send + Sync>,
    /// Owned by the device's `ImageUploadGuard`; flips to `false` on device loss / shutdown.
    pub alive: Weak<AtomicBool>,
}

impl PublishedTail {
    #[inline]
    pub fn is_live(&self) -> bool {
        self.alive
            .upgrade()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

struct ResidentEntry {
    device_key: u64,
    generation: u64,
    handle: GpuImageHandle,
    /// Owned by the device's `ImageUploadGuard`; flips to `false` on device loss and drops when
    /// the device shuts down so stale GPU handles are never returned or pinned.
    alive: Weak<AtomicBool>,
}

impl ResidentEntry {
    #[inline]
    fn is_live(&self) -> bool {
        self.alive
            .upgrade()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

#[derive(Clone, Copy, Default)]
enum PendingReload {
    #[default]
    None,
    Device(u64),
    All,
}

#[derive(Default)]
struct GpuResidentInner {
    entries: Vec<ResidentEntry>,
    /// Device-shared published tails kept for the lifetime of this image handle (independent of
    /// head eviction, invalidated only on device loss or handle drop).
    tails: Vec<PublishedTail>,
    /// `(device_key, generation)` pairs currently queued or uploading on a worker thread.
    in_flight: Vec<(u64, u64)>,
    /// `(device_key, generation, level)` tail mips currently queued or uploading on a worker thread.
    in_flight_tails: Vec<(u64, u64, usize)>,
    /// Target device awaiting an async `with_gpu_only(true)` reload before GPU upload.
    pending_reload: PendingReload,
    pins: Vec<(u64, u32)>,
    last_published: Option<(u64, u64)>,
}

/// Per-image off-UI-thread GPU residency slot, shared by [`State`] and [`crate::Pixels`].
///
/// Atomic mirrors (`has_resident`, `has_tail`) allow lock-free fast rejection without reserving
/// any sentinel `device_key` value (the first `DeviceKey::next()` in a process is `0`).
pub struct GpuResidentSlot {
    has_resident: AtomicBool,
    has_tail: AtomicBool,
    warm_requested: AtomicBool,
    has_pins: AtomicBool,
    inner: Mutex<GpuResidentInner>,
}

impl GpuResidentSlot {
    pub(crate) fn new() -> Self {
        Self {
            has_resident: AtomicBool::new(false),
            has_tail: AtomicBool::new(false),
            warm_requested: AtomicBool::new(false),
            has_pins: AtomicBool::new(false),
            inner: Mutex::new(GpuResidentInner::default()),
        }
    }

    #[inline]
    pub(crate) fn mark_warm_requested(&self) {
        self.warm_requested.store(true, Ordering::Release);
    }

    #[inline]
    pub(crate) fn warm_requested(&self) -> bool {
        self.warm_requested.load(Ordering::Acquire)
    }

    /// Drops all cached GPU head/tail handles when stale-while-revalidate swaps pixels in place.
    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
    pub(crate) fn clear_all(&self) {
        let (entries, tails) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.in_flight.clear();
            inner.in_flight_tails.clear();
            inner.pending_reload = PendingReload::None;
            inner.last_published = None;
            self.has_resident.store(false, Ordering::Release);
            self.has_tail.store(false, Ordering::Release);
            (
                std::mem::take(&mut inner.entries),
                std::mem::take(&mut inner.tails),
            )
        };
        drop(entries);
        drop(tails);
    }

    pub(crate) fn note_pending_reload(&self, target_device: Option<u64>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.pending_reload = match (inner.pending_reload, target_device) {
            (PendingReload::None, Some(k)) => PendingReload::Device(k),
            (_, None) => PendingReload::All,
            (PendingReload::Device(prev), Some(k)) if prev == k => PendingReload::Device(k),
            _ => PendingReload::All,
        };
    }

    pub(crate) fn take_pending_reload_device(&self) -> Option<Option<u64>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match std::mem::take(&mut inner.pending_reload) {
            PendingReload::None => None,
            PendingReload::All => Some(None),
            PendingReload::Device(k) => Some(Some(k)),
        }
    }

    /// Prunes head entries whose owning device is lost or dropped, returning dead handles to drop
    /// outside `self.inner`.
    fn prune_dead(inner: &mut GpuResidentInner, has_resident: &AtomicBool) -> Vec<GpuImageHandle> {
        let mut dead = Vec::new();
        let mut i = 0;
        while i < inner.entries.len() {
            if inner.entries[i].is_live() {
                i += 1;
            } else {
                dead.push(inner.entries.swap_remove(i).handle);
            }
        }
        has_resident.store(!inner.entries.is_empty(), Ordering::Release);
        dead
    }

    fn prune_dead_tails(inner: &mut GpuResidentInner, has_tail: &AtomicBool) -> Vec<PublishedTail> {
        let mut dead = Vec::new();
        let mut i = 0;
        while i < inner.tails.len() {
            if inner.tails[i].is_live() {
                i += 1;
            } else {
                dead.push(inner.tails.swap_remove(i));
            }
        }
        has_tail.store(!inner.tails.is_empty(), Ordering::Release);
        dead
    }

    /// Publishes a device-shared tail entry for `(tail.device_key, tail.generation, tail.level)`.
    pub(crate) fn publish_tail(&self, tail: PublishedTail) -> bool {
        let mut dropped = Vec::new();
        let published = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            dropped.extend(Self::prune_dead_tails(&mut inner, &self.has_tail));
            let superseded = inner
                .tails
                .iter()
                .any(|t| t.device_key == tail.device_key && t.generation > tail.generation)
                || inner
                    .in_flight_tails
                    .iter()
                    .any(|&(k, g, _)| k == tail.device_key && g > tail.generation);
            inner
                .in_flight_tails
                .retain(|&(k, g, lv)| !(k == tail.device_key && g == tail.generation && lv == tail.level));
            if superseded || !tail.is_live() {
                dropped.push(tail);
                self.has_tail.store(!inner.tails.is_empty(), Ordering::Release);
                false
            } else {
                let mut i = 0;
                while i < inner.tails.len() {
                    let replace = inner.tails[i].device_key == tail.device_key
                        && (inner.tails[i].generation != tail.generation
                            || inner.tails[i].level == tail.level);
                    if replace {
                        dropped.push(inner.tails.swap_remove(i));
                    } else {
                        i += 1;
                    }
                }
                inner.tails.push(tail);
                self.has_tail.store(true, Ordering::Release);
                true
            }
        };
        drop(dropped);
        published
    }

    /// Returns clones of every live published device-shared tail so follower states share the
    /// exact same `Arc` texture and `Arc` slot lease without allocating another tail slot.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn clone_live_tails(&self) -> Vec<PublishedTail> {
        if !self.has_tail.load(Ordering::Acquire) {
            return Vec::new();
        }
        let (tails, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead_tails(&mut inner, &self.has_tail);
            (inner.tails.clone(), dead)
        };
        drop(dead);
        tails
    }

    /// Returns the largest published live device-shared tail (smallest mip `level`) for
    /// `(device_key, generation)`, if any.
    pub(crate) fn get_tail(&self, device_key: u64, generation: u64) -> Option<PublishedTail> {
        if !self.has_tail.load(Ordering::Acquire) {
            return None;
        }
        let (found, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead_tails(&mut inner, &self.has_tail);
            let found = inner
                .tails
                .iter()
                .filter(|t| t.device_key == device_key && t.generation == generation)
                .min_by_key(|t| t.level)
                .cloned();
            (found, dead)
        };
        drop(dead);
        found
    }

    /// Returns the exact published live device-shared tail for `(device_key, generation, level)`.
    pub(crate) fn get_tail_level(
        &self,
        device_key: u64,
        generation: u64,
        level: usize,
    ) -> Option<PublishedTail> {
        if !self.has_tail.load(Ordering::Acquire) {
            return None;
        }
        let (found, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead_tails(&mut inner, &self.has_tail);
            let found = inner
                .tails
                .iter()
                .find(|t| t.device_key == device_key && t.generation == generation && t.level == level)
                .cloned();
            (found, dead)
        };
        drop(dead);
        found
    }

    /// Returns the largest live published device-shared tail matching `generation` (used before an
    /// `ImageAtlas` binds to a specific `device_key`).
    pub(crate) fn get_any_live_tail(&self, generation: u64) -> Option<PublishedTail> {
        if !self.has_tail.load(Ordering::Acquire) {
            return None;
        }
        let (found, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead_tails(&mut inner, &self.has_tail);
            let found = inner
                .tails
                .iter()
                .filter(|t| t.generation == generation)
                .min_by_key(|t| t.level)
                .cloned();
            (found, dead)
        };
        drop(dead);
        found
    }

    /// Returns any live published device-shared tail matching `(generation, level)`.
    pub(crate) fn get_any_live_tail_level(
        &self,
        generation: u64,
        level: usize,
    ) -> Option<PublishedTail> {
        if !self.has_tail.load(Ordering::Acquire) {
            return None;
        }
        let (found, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead_tails(&mut inner, &self.has_tail);
            let found = inner
                .tails
                .iter()
                .find(|t| t.generation == generation && t.level == level)
                .cloned();
            (found, dead)
        };
        drop(dead);
        found
    }

    /// Whether a live device-shared tail is already published for `(device_key, generation)`.
    pub(crate) fn has_live_tail(&self, device_key: u64, generation: u64) -> bool {
        if !self.has_tail.load(Ordering::Acquire) {
            return false;
        }
        let (ok, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead_tails(&mut inner, &self.has_tail);
            let ok = inner
                .tails
                .iter()
                .any(|t| t.device_key == device_key && t.generation == generation);
            (ok, dead)
        };
        drop(dead);
        ok
    }

    /// Whether a live device-shared tail is already published for `(device_key, generation, level)`.
    pub(crate) fn has_live_tail_level(&self, device_key: u64, generation: u64, level: usize) -> bool {
        if !self.has_tail.load(Ordering::Acquire) {
            return false;
        }
        let (ok, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead_tails(&mut inner, &self.has_tail);
            let ok = inner
                .tails
                .iter()
                .any(|t| t.device_key == device_key && t.generation == generation && t.level == level);
            (ok, dead)
        };
        drop(dead);
        ok
    }

    /// Marks `(device_key, generation, level)` tail upload in flight if not already published or
    /// queued.
    pub(crate) fn try_begin_tail_upload(
        &self,
        device_key: u64,
        generation: u64,
        level: usize,
    ) -> bool {
        let (started, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead_tails(&mut inner, &self.has_tail);
            let exists = inner
                .tails
                .iter()
                .any(|t| t.device_key == device_key && t.generation == generation && t.level == level);
            let in_flight = inner
                .in_flight_tails
                .iter()
                .any(|&(k, g, lv)| k == device_key && g == generation && lv == level);
            if exists || in_flight {
                (false, dead)
            } else {
                inner.in_flight_tails.push((device_key, generation, level));
                (true, dead)
            }
        };
        drop(dead);
        started
    }

    pub(crate) fn cancel_tail_upload(&self, device_key: u64, generation: u64, level: usize) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .in_flight_tails
            .retain(|&(k, g, lv)| !(k == device_key && g == generation && lv == level));
    }

    /// Returns the published live GPU handle for `(device_key, generation)`, if resident.
    pub(crate) fn get_handle(&self, device_key: u64, generation: u64) -> Option<GpuImageHandle> {
        if !self.has_resident.load(Ordering::Acquire) {
            return None;
        }
        let (found, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead(&mut inner, &self.has_resident);
            let found = inner
                .entries
                .iter()
                .find(|e| e.device_key == device_key && e.generation == generation)
                .map(|e| Arc::clone(&e.handle));
            (found, dead)
        };
        drop(dead);
        found
    }

    /// Returns any published live GPU handle matching `generation` (used when `ImageAtlas` has not
    /// yet bound to a specific `device_key`, e.g. on frame 0 after `Image::warm()`).
    pub(crate) fn get_any_live_handle(&self, generation: u64) -> Option<(u64, GpuImageHandle)> {
        if !self.has_resident.load(Ordering::Acquire) {
            return None;
        }
        let (found, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead(&mut inner, &self.has_resident);
            let found = inner
                .entries
                .iter()
                .find(|e| e.generation == generation)
                .map(|e| (e.device_key, Arc::clone(&e.handle)));
            (found, dead)
        };
        drop(dead);
        found
    }

    /// Whether this image currently has a live published GPU texture on `device_key` and no
    /// in-flight upload is still finalizing residency registration or CPU-RAM release for it.
    pub(crate) fn is_resident_on(&self, device_key: u64) -> bool {
        if !self.has_resident.load(Ordering::Acquire) {
            return false;
        }
        let (ok, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead(&mut inner, &self.has_resident);
            let ok = inner.entries.iter().any(|e| e.device_key == device_key)
                && !inner.in_flight.iter().any(|&(k, _)| k == device_key);
            (ok, dead)
        };
        drop(dead);
        ok
    }

    /// Whether this image has a live published GPU texture and no live registered uploader is
    /// still mid-upload for it.
    pub(crate) fn is_resident(&self) -> bool {
        if !self.has_resident.load(Ordering::Acquire) {
            return false;
        }
        let (has_live, in_flight_devices, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead(&mut inner, &self.has_resident);
            let has_live = !inner.entries.is_empty();
            let in_flight_devices: Vec<u64> = if has_live && !inner.in_flight.is_empty() {
                inner.in_flight.iter().map(|&(k, _)| k).collect()
            } else {
                Vec::new()
            };
            (has_live, in_flight_devices, dead)
        };
        drop(dead);
        if !has_live {
            return false;
        }
        !in_flight_devices.into_iter().any(has_live_uploader)
    }

    /// Whether `(device_key, generation)` is already resident (live) or queued/uploading.
    pub(crate) fn is_resident_or_in_flight(&self, device_key: u64, generation: u64) -> bool {
        let (active, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead(&mut inner, &self.has_resident);
            let active = inner
                .entries
                .iter()
                .any(|e| e.device_key == device_key && e.generation == generation)
                || inner
                    .in_flight
                    .iter()
                    .any(|&(k, g)| k == device_key && g == generation);
            (active, dead)
        };
        drop(dead);
        active
    }

    /// Marks `(device_key, generation)` in flight if not already resident or uploading.
    pub(crate) fn try_begin_upload(&self, device_key: u64, generation: u64) -> bool {
        let (started, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let dead = Self::prune_dead(&mut inner, &self.has_resident);
            let already_resident = inner
                .entries
                .iter()
                .any(|e| e.device_key == device_key && e.generation == generation);
            let already_in_flight = inner
                .in_flight
                .iter()
                .any(|&(k, g)| k == device_key && g == generation);
            if already_resident || already_in_flight {
                (false, dead)
            } else {
                inner.in_flight.push((device_key, generation));
                (true, dead)
            }
        };
        drop(dead);
        started
    }

    /// Atomically publishes a completed GPU texture handle for `(device_key, generation)` and
    /// drops any replaced or dead handles outside the lock.
    pub(crate) fn publish_entry(
        &self,
        device_key: u64,
        generation: u64,
        alive: Weak<AtomicBool>,
        handle: GpuImageHandle,
    ) -> bool {
        let mut dropped = Vec::new();
        let published = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            dropped.extend(Self::prune_dead(&mut inner, &self.has_resident));
            let superseded = inner
                .entries
                .iter()
                .any(|e| e.device_key == device_key && e.generation > generation)
                || inner
                    .in_flight
                    .iter()
                    .any(|&(k, g)| k == device_key && g > generation);
            if superseded || !alive.upgrade().is_some_and(|f| f.load(Ordering::Acquire)) {
                inner
                    .in_flight
                    .retain(|&(k, g)| !(k == device_key && g == generation));
                dropped.push(handle);
                self.has_resident
                    .store(!inner.entries.is_empty(), Ordering::Release);
                false
            } else {
                let mut i = 0;
                while i < inner.entries.len() {
                    if inner.entries[i].device_key == device_key {
                        dropped.push(inner.entries.swap_remove(i).handle);
                    } else {
                        i += 1;
                    }
                }
                inner.entries.push(ResidentEntry { device_key, generation, handle, alive });
                inner.last_published = Some((device_key, generation));
                self.has_resident.store(true, Ordering::Release);
                true
            }
        };
        drop(dropped);
        published
    }

    /// Clears `(device_key, generation)` from `in_flight` once publication and CPU-RAM release
    /// have completed.
    pub(crate) fn finish_in_flight(&self, device_key: u64, generation: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .in_flight
            .retain(|&(k, g)| !(k == device_key && g == generation));
    }

    /// Clears an aborted or failed in-flight upload attempt so a later draw or `warm()` can retry.
    pub(crate) fn cancel_upload(&self, device_key: u64, generation: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .in_flight
            .retain(|&(k, g)| !(k == device_key && g == generation));
    }

    /// Evicts any published GPU **head** handle belonging to `device_key`, dropping the GPU
    /// texture handle strictly outside the mutex. Live device-shared tails are never evicted here
    /// (they are invalidated automatically via `PublishedTail::alive` on device loss or freed when
    /// the last `Image` handle drops).
    pub fn evict_device(&self, device_key: u64) {
        let mut dropped = Vec::new();
        let mut dead_tails = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.in_flight.retain(|&(k, _)| k != device_key);
            let mut i = 0;
            while i < inner.entries.len() {
                if inner.entries[i].device_key == device_key || !inner.entries[i].is_live() {
                    dropped.push(inner.entries.swap_remove(i).handle);
                } else {
                    i += 1;
                }
            }
            self.has_resident
                .store(!inner.entries.is_empty(), Ordering::Release);
            dead_tails.extend(Self::prune_dead_tails(&mut inner, &self.has_tail));
        }
        drop(dropped);
        drop(dead_tails);
    }

    /// Atomically evicts stale GPU **head** handles on `device_key` only when
    /// `(device_key, generation)` is neither live-resident nor currently in flight, preventing a
    /// concurrent enqueue from losing its in-flight marker between check and eviction.
    pub(crate) fn evict_device_if_idle(&self, device_key: u64, generation: u64) {
        let mut dropped = Vec::new();
        let mut dead_tails = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            dropped.extend(Self::prune_dead(&mut inner, &self.has_resident));
            let busy = inner
                .entries
                .iter()
                .any(|e| e.device_key == device_key && e.generation == generation)
                || inner
                    .in_flight
                    .iter()
                    .any(|&(k, g)| k == device_key && g == generation);
            if !busy {
                inner.in_flight.retain(|&(k, _)| k != device_key);
                let mut i = 0;
                while i < inner.entries.len() {
                    if inner.entries[i].device_key == device_key {
                        dropped.push(inner.entries.swap_remove(i).handle);
                    } else {
                        i += 1;
                    }
                }
                self.has_resident
                    .store(!inner.entries.is_empty(), Ordering::Release);
            }
            dead_tails.extend(Self::prune_dead_tails(&mut inner, &self.has_tail));
        }
        drop(dropped);
        drop(dead_tails);
    }
}
