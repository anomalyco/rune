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

pub use dispatch::{GpuImageUploader, register_gpu_uploader, unregister_gpu_uploader};
pub(crate) use dispatch::{
    dispatch_gpu_upload, dispatch_gpu_upload_for_pixels, has_live_uploader,
    publish_budget_tails_on_decode, start_budget_heads_after_decode,
};

use crate::{BlockFormat, ColorGamut, Decoded, GpuOnlyImage, ImageId, State, TailPageMeta};

/// Side-length ceiling for shared shelf-atlas placement of decoded still images.
///
/// Decoded still images with `width > STANDALONE_IMAGE_THRESHOLD || height > STANDALONE_IMAGE_THRESHOLD`,
/// images explicitly warmed with [`crate::Image::warm`], and all block-compressed images receive a
/// dedicated per-image multi-mip GPU texture uploaded off the UI thread so they never share a
/// growing shelf page and never re-upload on page growth.
pub const STANDALONE_IMAGE_THRESHOLD: u32 = 256;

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
    /// Target device awaiting an async `with_gpu_only(true)` reload before GPU upload.
    pending_reload: PendingReload,
}

/// Per-image off-UI-thread GPU residency slot, shared by [`State`] and [`crate::Pixels`].
///
/// Atomic mirrors (`has_resident`, `has_tail`) allow lock-free fast rejection without reserving
/// any sentinel `device_key` value (the first `DeviceKey::next()` in a process is `0`).
pub struct GpuResidentSlot {
    has_resident: AtomicBool,
    has_tail: AtomicBool,
    warm_requested: AtomicBool,
    inner: Mutex<GpuResidentInner>,
}

impl GpuResidentSlot {
    pub(crate) fn new() -> Self {
        Self {
            has_resident: AtomicBool::new(false),
            has_tail: AtomicBool::new(false),
            warm_requested: AtomicBool::new(false),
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

    /// Publishes a device-shared tail entry for `(tail.device_key, tail.generation)`.
    pub(crate) fn publish_tail(&self, tail: PublishedTail) -> bool {
        let mut dropped = Vec::new();
        let published = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            dropped.extend(Self::prune_dead_tails(&mut inner, &self.has_tail));
            let mut i = 0;
            while i < inner.tails.len() {
                if inner.tails[i].device_key == tail.device_key {
                    dropped.push(inner.tails.swap_remove(i));
                } else {
                    i += 1;
                }
            }
            if tail.is_live() {
                inner.tails.push(tail);
                self.has_tail.store(true, Ordering::Release);
                true
            } else {
                dropped.push(tail);
                self.has_tail.store(!inner.tails.is_empty(), Ordering::Release);
                false
            }
        };
        drop(dropped);
        published
    }

    /// Returns the published live device-shared tail for `(device_key, generation)`, if any.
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
                .find(|t| t.device_key == device_key && t.generation == generation)
                .cloned();
            (found, dead)
        };
        drop(dead);
        found
    }

    /// Returns any live published device-shared tail matching `generation` (used before an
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
                .find(|t| t.generation == generation)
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
            let mut i = 0;
            while i < inner.entries.len() {
                if inner.entries[i].device_key == device_key {
                    dropped.push(inner.entries.swap_remove(i).handle);
                } else {
                    i += 1;
                }
            }
            if alive.upgrade().is_some_and(|f| f.load(Ordering::Acquire)) {
                inner.entries.push(ResidentEntry {
                    device_key,
                    generation,
                    handle,
                    alive,
                });
                self.has_resident.store(true, Ordering::Release);
                true
            } else {
                inner
                    .in_flight
                    .retain(|&(k, g)| !(k == device_key && g == generation));
                dropped.push(handle);
                self.has_resident
                    .store(!inner.entries.is_empty(), Ordering::Release);
                false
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
}

/// Decoded still-image snapshot handed to an off-UI-thread [`GpuImageUploader`].
pub struct GpuUploadPayload {
    pub id: ImageId,
    pub source_id: u64,
    pub generation: u64,
    pub gamut: ColorGamut,
    decoded: Arc<Decoded>,
    gpu_only: Option<Arc<GpuOnlyImage>>,
    slot: Weak<GpuResidentSlot>,
    state: Weak<State>,
    waker: Option<rune_core::Waker>,
    /// Whether publishing the head should invoke `waker` (`false` when the decode job already
    /// published the tail and fired the single wake for this image).
    wake_cache: bool,
}

impl GpuUploadPayload {
    pub(super) fn new(
        state: &Arc<State>,
        generation: u64,
        decoded: Arc<Decoded>,
        gpu_only: Option<Arc<GpuOnlyImage>>,
        wake_cache: bool,
    ) -> Self {
        Self {
            id: state.id,
            source_id: state.pixels.id,
            generation,
            gamut: decoded.gamut,
            decoded,
            gpu_only,
            slot: Arc::downgrade(&state.gpu),
            state: Arc::downgrade(state),
            waker: state.waker.clone(),
            wake_cache,
        }
    }

    /// Whether at least one `Image` or drawn `Pixels` handle still keeps this image alive.
    #[inline]
    pub fn is_alive(&self) -> bool {
        self.state.strong_count() > 0
    }

    /// Base mip-0 dimensions `[width, height]`.
    #[inline]
    pub fn size(&self) -> [u32; 2] {
        self.decoded.size().unwrap_or([0, 0])
    }

    /// Total number of mip levels in this image (`>= 1` for non-empty images).
    #[inline]
    pub fn mip_count(&self) -> usize {
        self.decoded.mip_count()
    }

    /// Whether this image stores block-compressed (ASTC / BC7) mip levels.
    #[inline]
    pub fn is_blocks(&self) -> bool {
        self.decoded.blocks.is_some()
    }

    /// Block-compressed upload metadata when [`Self::is_blocks`] is true.
    pub fn block_info(&self) -> Option<BlockUploadInfo> {
        let blocks = self.decoded.blocks.as_deref()?;
        Some(BlockUploadInfo {
            format: blocks.format,
            srgb: blocks.srgb,
            premultiplied: blocks.premultiplied,
            base_size: blocks.size,
            mip_count: blocks.mip_count() as u32,
            total_block_bytes: blocks.total_bytes,
            max_alloc: blocks.max_alloc,
        })
    }

    /// Borrows `(width, height, block_bytes)` for compressed mip `level`.
    pub fn block_level(&self, level: usize) -> Option<(u32, u32, &[u8])> {
        let blocks = self.decoded.blocks.as_deref()?;
        let (w, h) = blocks.level_dimensions(level)?;
        let bytes = blocks.level_bytes(level)?;
        Some((w, h, bytes))
    }

    /// Software-decodes compressed mip `level` into tightly packed RGBA8 bytes in native encoding.
    pub fn decode_block_level_rgba(&self, level: usize) -> Option<(u32, u32, Vec<u8>)> {
        self.decoded.blocks.as_deref()?.decode_level_raw_rgba(level)
    }

    /// Borrows linear-premultiplied RGBA8 `(width, height, bytes)` for mip `level`, building any
    /// lazy sub-mips on the calling (worker) thread so the UI thread never computes mips.
    pub fn rgba_mip(&self, level: usize) -> Option<(u32, u32, &[u8])> {
        let mip = self.decoded.mips.get(level)?;
        Some((mip.width, mip.height, mip.pixels.as_ref()))
    }

    /// Whether a live device-shared tail is already published on `device_key` for this generation.
    #[inline]
    pub fn has_live_tail(&self, device_key: u64) -> bool {
        self.slot
            .upgrade()
            .is_some_and(|s| s.has_live_tail(device_key, self.generation))
    }

    /// Publishes a completed device-shared tail into this image's [`GpuResidentSlot`].
    pub fn publish_tail(&self, tail: PublishedTail) -> bool {
        let Some(slot) = self.slot.upgrade() else {
            return false;
        };
        slot.publish_tail(tail)
    }

    /// Releases CPU pixel buffers for a `with_gpu_only(true)` tail-only image (`head_mips == 0`)
    /// once its device-shared tail has been uploaded.
    pub fn release_gpu_only_cpu(&self) {
        if let Some(gpu_only) = &self.gpu_only {
            gpu_only.release_cpu(&self.decoded);
        }
    }

    /// Atomically publishes the completed GPU texture `handle`, releases CPU pixels immediately
    /// for `with_gpu_only(true)` images, and wakes subscribed windows and (when `wake_cache`) the
    /// cache waker.
    pub fn publish(
        &self,
        device_key: u64,
        alive: Weak<AtomicBool>,
        handle: GpuImageHandle,
    ) -> Option<Weak<GpuResidentSlot>> {
        self.publish_with_budget(device_key, alive, handle, None)
    }

    /// Like [`Self::publish`], also atomically registering the uploaded head texture with the
    /// process-wide GPU residency coordinator BEFORE clearing `in_flight` and waking windows so
    /// observers of `is_resident()` always see up-to-date `ImageCache::gpu_stats()`.
    pub fn publish_with_budget(
        &self,
        device_key: u64,
        alive: Weak<AtomicBool>,
        handle: GpuImageHandle,
        budget_head: Option<(u64, Arc<dyn crate::residency::GpuHeadControl>, bool)>,
    ) -> Option<Weak<GpuResidentSlot>> {
        let slot = self.slot.upgrade()?;
        if !slot.publish_entry(device_key, self.generation, alive, handle) {
            if let Some((_, ctrl, _)) = budget_head {
                ctrl.release();
            }
            return None;
        }
        if let Some((bytes, ctrl, supports_purgeable)) = budget_head {
            self.register_budget_head(device_key, bytes, ctrl, supports_purgeable);
        }
        if let Some(gpu_only) = &self.gpu_only {
            gpu_only.release_cpu(&self.decoded);
        }
        slot.finish_in_flight(device_key, self.generation);
        if let Some(state) = self.state.upgrade() {
            state.pixels.notify_all();
        }
        if self.wake_cache
            && let Some(waker) = &self.waker
        {
            let _res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker()));
        }
        Some(Arc::downgrade(&slot))
    }

    /// Weak handle to this payload's [`GpuResidentSlot`], used to construct a [`crate::GpuHeadControl`]
    /// before calling [`Self::publish_with_budget`].
    #[inline]
    pub fn slot_weak(&self) -> Weak<GpuResidentSlot> {
        Weak::clone(&self.slot)
    }

    /// Registers the newly uploaded off-UI-thread head texture with the process-wide GPU
    /// residency coordinator (when a budget is active), enforcing the global LRU budget.
    pub fn register_budget_head(
        &self,
        device_key: u64,
        bytes: u64,
        control: Arc<dyn crate::residency::GpuHeadControl>,
        supports_purgeable: bool,
    ) {
        if !crate::residency::gpu_budget_active() {
            return;
        }
        let Some(state) = self.state.upgrade() else {
            control.release();
            return;
        };
        crate::residency::register_head(crate::residency::HeadRegistration {
            scope: crate::residency::device_scope(device_key),
            source_id: self.source_id,
            generation: self.generation,
            bytes,
            live: Arc::downgrade(&state.pixels.inner),
            atlas_id: None,
            control: Some(control),
            supports_purgeable,
        });
    }

    /// Clears the in-flight marker after a cancelled or failed upload so a future draw can retry.
    pub fn cancel(&self, device_key: u64) {
        if let Some(slot) = self.slot.upgrade() {
            slot.cancel_upload(device_key, self.generation);
        }
    }
}
