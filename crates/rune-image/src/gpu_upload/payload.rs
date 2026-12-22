//! Decoded still-image snapshot (`GpuUploadPayload`) handed to an off-UI-thread
//! [`super::GpuImageUploader`].

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};

use super::{BlockUploadInfo, GpuImageHandle, GpuResidentSlot, PublishedTail};
use crate::{ColorGamut, Decoded, GpuOnlyImage, ImageId, State};

/// Decoded still-image snapshot handed to an off-UI-thread [`super::GpuImageUploader`].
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
    /// When `Some(level)`, this job publishes ONLY the requested `<= 64 px` tail mip `level` into
    /// the device tail pool (leaving any existing head untouched).
    pub target_tail_level: Option<usize>,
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
        if gpu_only.is_some() {
            crate::place::retain_gpu_only_payload(state.pixels.id, generation);
        }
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
            target_tail_level: None,
            wake_cache,
        }
    }

    pub(super) fn new_tail_level(
        state: &Arc<State>,
        generation: u64,
        decoded: Arc<Decoded>,
        gpu_only: Option<Arc<GpuOnlyImage>>,
        level: usize,
    ) -> Self {
        if gpu_only.is_some() {
            crate::place::retain_gpu_only_payload(state.pixels.id, generation);
        }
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
            target_tail_level: Some(level),
            wake_cache: false,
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

    /// Whether a live device-shared tail is already published for `(device_key, level)`.
    #[inline]
    pub fn has_live_tail_level(&self, device_key: u64, level: usize) -> bool {
        self.slot
            .upgrade()
            .is_some_and(|s| s.has_live_tail_level(device_key, self.generation, level))
    }

    /// Notifies subscribed windows after an on-demand tail mip level publishes into the device
    /// tail pool so they swap from the fallback tail to the exact requested mip level.
    pub fn notify_tail_published(&self) {
        if let Some(state) = self.state.upgrade() {
            state.pixels.notify_all();
        }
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
        let _alloc_id = crate::residency::register_head(crate::residency::HeadRegistration {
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
            if let Some(level) = self.target_tail_level {
                slot.cancel_tail_upload(device_key, self.generation, level);
            } else {
                slot.cancel_upload(device_key, self.generation);
            }
        }
    }
}

impl Drop for GpuUploadPayload {
    fn drop(&mut self) {
        if self.gpu_only.is_some() {
            crate::place::release_gpu_only_payload(self.source_id, self.generation);
        }
    }
}
