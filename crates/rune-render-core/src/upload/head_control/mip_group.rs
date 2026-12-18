//! Checked block/RGBA texture-copy layout validation and shared multi-mip residency head control
//! for single-mip owned block textures.

use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Weak;
use std::sync::{Arc, Mutex};

use rune_image::pixels::{BlockUpload, ImageAtlas};
#[cfg(not(target_arch = "wasm32"))]
use rune_image::GpuResidentSlot;
use rune_image::{BlockFormat, GpuHeadControl};

#[cfg(target_arch = "wasm32")]
use super::WasmHeadTexture;
use crate::Renderer;

/// Returns the maximum mip level count for a `w × h` texture (`0` when either axis is zero).
#[inline]
pub(crate) fn max_mip_level_count(w: u32, h: u32) -> u32 {
    if w == 0 || h == 0 {
        0
    } else {
        u32::BITS - w.max(h).leading_zeros()
    }
}

/// Validates `format` and rounds positive `(w, h)` up to block-aligned physical dimensions
/// bounded by `max_dim`, returning `None` on invalid formats, zero axes, or arithmetic overflow.
#[inline]
pub(crate) fn checked_block_phys_dims(
    format: BlockFormat,
    w: u32,
    h: u32,
    max_dim: u32,
) -> Option<(u32, u32)> {
    if !format.is_valid() || w == 0 || h == 0 {
        return None;
    }
    let (bw, bh) = format.block_dimensions();
    let pw = w.checked_next_multiple_of(bw)?;
    let ph = h.checked_next_multiple_of(bh)?;
    (pw.max(ph) <= max_dim).then_some((pw, ph))
}

/// Validates a tightly packed 16-byte-per-block upload slice for `(virt_w, virt_h)` and returns
/// `(phys_w, phys_h, bytes_per_row, rows_per_image)`.
#[inline]
pub(crate) fn checked_block_write_layout(
    format: BlockFormat,
    virt_w: u32,
    virt_h: u32,
    max_dim: u32,
    bytes_len: usize,
) -> Option<(u32, u32, u32, u32)> {
    let (pw, ph) = checked_block_phys_dims(format, virt_w, virt_h, max_dim)?;
    let (bw, bh) = format.block_dimensions();
    let row_bytes = (pw / bw).checked_mul(16)?;
    let rows = ph / bh;
    let total = (row_bytes as usize).checked_mul(rows as usize)?;
    (total <= bytes_len && total <= isize::MAX as usize).then_some((pw, ph, row_bytes, rows))
}

/// Validates a tightly packed RGBA8 upload slice for `(w, h)` bounded by `max_dim` and returns
/// `bytes_per_row`.
#[inline]
pub(crate) fn checked_rgba_write_layout(
    w: u32,
    h: u32,
    max_dim: u32,
    bytes_len: usize,
) -> Option<u32> {
    if w == 0 || h == 0 || w.max(h) > max_dim {
        return None;
    }
    let bpr = w.checked_mul(4)?;
    let total = (bpr as usize).checked_mul(h as usize)?;
    (total <= bytes_len && total <= isize::MAX as usize).then_some(bpr)
}

/// Validates every present mip level in `0..mip_count` against the target physical base texture
/// dimensions before creating the GPU texture.
pub(crate) fn validate_block_upload_mips(
    upload: &BlockUpload,
    format: BlockFormat,
    phys_base_w: u32,
    phys_base_h: u32,
    mip_count: u32,
    max_dim: u32,
) -> bool {
    if !format.is_valid() || mip_count > max_mip_level_count(phys_base_w, phys_base_h) {
        return false;
    }
    for lv in 0..mip_count {
        if let Some((virt_w, virt_h, bytes)) = upload.level(lv as usize) {
            let Some((pw, ph, _, _)) =
                checked_block_write_layout(format, virt_w, virt_h, max_dim, bytes.len())
            else {
                return false;
            };
            let mip_w = phys_base_w.checked_shr(lv).unwrap_or(0).max(1);
            let mip_h = phys_base_h.checked_shr(lv).unwrap_or(0).max(1);
            if checked_block_phys_dims(format, mip_w, mip_h, max_dim) != Some((pw, ph)) {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
pub(crate) struct MipGroupProbe {
    pub(crate) destroyed: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) dropped: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) volatile: Arc<AtomicBool>,
}

#[cfg(test)]
impl Drop for MipGroupProbe {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
impl MipGroupProbe {
    #[cfg(not(target_arch = "wasm32"))]
    fn set_purgeable(&self, state: rune_gpu::PurgeableState) -> rune_gpu::PurgeableState {
        let prev = if self.volatile.load(Ordering::Acquire) {
            rune_gpu::PurgeableState::Volatile
        } else {
            rune_gpu::PurgeableState::NonVolatile
        };
        match state {
            rune_gpu::PurgeableState::KeepCurrent => {}
            rune_gpu::PurgeableState::Volatile => self.volatile.store(true, Ordering::Release),
            rune_gpu::PurgeableState::NonVolatile | rune_gpu::PurgeableState::Empty => {
                self.volatile.store(false, Ordering::Release);
            }
        }
        prev
    }
}

/// Target-appropriate single-texture handle owned by [`OwnedMipGroupControl`].
enum ManagedSingleTexture {
    #[cfg(not(target_arch = "wasm32"))]
    Gpu(rune_gpu::Texture),
    #[cfg(target_arch = "wasm32")]
    Gpu(WasmHeadTexture),
    #[cfg(test)]
    Probe(MipGroupProbe),
}

impl ManagedSingleTexture {
    fn new(texture: rune_gpu::Texture) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self::Gpu(texture)
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self::Gpu(WasmHeadTexture::new(texture))
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn set_purgeable(&self, state: rune_gpu::PurgeableState) -> Option<rune_gpu::PurgeableState> {
        match self {
            Self::Gpu(tex) => rune_gpu::set_texture_purgeable(tex, state),
            #[cfg(test)]
            Self::Probe(probe) => Some(probe.set_purgeable(state)),
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn is_live(&self) -> bool {
        match self {
            Self::Gpu(tex) => tex.is_live(),
            #[cfg(test)]
            Self::Probe(probe) => probe.destroyed.load(Ordering::Acquire) == 0,
        }
    }

    fn destroy(self, supports_purgeable: bool) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Gpu(tex) => {
                if supports_purgeable {
                    let _prev =
                        rune_gpu::set_texture_purgeable(&tex, rune_gpu::PurgeableState::Empty);
                }
                tex.destroy();
                drop(tex);
            }
            #[cfg(target_arch = "wasm32")]
            Self::Gpu(tex) => {
                let _ = supports_purgeable;
                tex.release();
            }
            #[cfg(test)]
            Self::Probe(probe) => {
                let _ = supports_purgeable;
                probe.destroyed.fetch_add(1, Ordering::AcqRel);
            }
        }
    }
}

/// Shared residency controller grouping single-mip owned GPU textures for one
/// `(source_id, generation)` head so uploading a sibling mip updates one combined logical byte
/// count and keeps sibling textures live until unbind or coordinator eviction.
pub(crate) struct OwnedMipGroupControl {
    entries: Mutex<Vec<(u32, ManagedSingleTexture, u64)>>,
    supports_purgeable: bool,
    #[cfg(not(target_arch = "wasm32"))]
    slot: Option<Weak<GpuResidentSlot>>,
    #[cfg(not(target_arch = "wasm32"))]
    device_key: u64,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    evict_count: std::sync::atomic::AtomicUsize,
}

impl OwnedMipGroupControl {
    pub(crate) fn new(supports_purgeable: bool) -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(Vec::new()),
            supports_purgeable,
            #[cfg(not(target_arch = "wasm32"))]
            slot: None,
            #[cfg(not(target_arch = "wasm32"))]
            device_key: 0,
            #[cfg(all(test, not(target_arch = "wasm32")))]
            evict_count: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn new_with_slot(
        supports_purgeable: bool,
        slot: Option<Weak<GpuResidentSlot>>,
        device_key: u64,
    ) -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(Vec::new()),
            supports_purgeable,
            slot,
            device_key,
            #[cfg(all(test, not(target_arch = "wasm32")))]
            evict_count: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn evict_count_for_test(&self) -> usize {
        self.evict_count.load(Ordering::Acquire)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn evict_slot(&self) {
        #[cfg(test)]
        self.evict_count.fetch_add(1, Ordering::AcqRel);
        if let Some(slot) = self.slot.as_ref().and_then(Weak::upgrade) {
            slot.evict_device(self.device_key);
        }
    }

    pub(crate) fn upsert_mip(
        &self,
        mip_level: u32,
        texture: rune_gpu::Texture,
        logical_bytes: u64,
    ) -> u64 {
        self.upsert_entry(mip_level, ManagedSingleTexture::new(texture), logical_bytes)
    }

    #[cfg(test)]
    pub(crate) fn upsert_probe_for_test(
        &self,
        mip_level: u32,
        probe: MipGroupProbe,
        logical_bytes: u64,
    ) -> u64 {
        self.upsert_entry(mip_level, ManagedSingleTexture::Probe(probe), logical_bytes)
    }

    fn upsert_entry(
        &self,
        mip_level: u32,
        wrapped: ManagedSingleTexture,
        logical_bytes: u64,
    ) -> u64 {
        let mut displaced = None;
        let total = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = entries.iter_mut().find(|(lv, _, _)| *lv == mip_level) {
                displaced = Some(std::mem::replace(&mut slot.1, wrapped));
                slot.2 = logical_bytes;
            } else {
                entries.push((mip_level, wrapped, logical_bytes));
            }
            entries.iter().fold(0u64, |acc, (_, _, bytes)| acc.saturating_add(*bytes))
        };
        if let Some(old) = displaced {
            old.destroy(self.supports_purgeable);
        }
        total
    }

    #[inline]
    pub(crate) fn supports_purgeable(&self) -> bool {
        self.supports_purgeable
    }

    /// Removes `mip_level`, dropping its handle without destroying sibling mips, and returns
    /// `(removed, remaining_bytes)` where `remaining_bytes` is `None` once the group is empty.
    pub(crate) fn remove_mip(&self, mip_level: u32) -> (bool, Option<u64>) {
        let (removed, remaining) = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let removed = entries
                .iter()
                .position(|(lv, _, _)| *lv == mip_level)
                .map(|pos| entries.swap_remove(pos));
            let remaining = (!entries.is_empty()).then(|| {
                entries.iter().fold(0u64, |acc, (_, _, bytes)| acc.saturating_add(*bytes))
            });
            (removed, remaining)
        };
        let did_remove = removed.is_some();
        drop(removed);
        (did_remove, remaining)
    }

    #[cfg(test)]
    pub(crate) fn mip_count_for_test(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    #[cfg(test)]
    pub(crate) fn total_bytes_for_test(&self) -> u64 {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .fold(0u64, |acc, (_, _, bytes)| acc.saturating_add(*bytes))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn set_volatile(&self) -> bool {
        if !self.supports_purgeable {
            return false;
        }
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.is_empty() {
            return false;
        }
        for (idx, (_, tex, _)) in entries.iter().enumerate() {
            if tex.set_purgeable(rune_gpu::PurgeableState::Volatile).is_none() {
                for (_, prev, _) in entries.iter().take(idx) {
                    let _prev = prev.set_purgeable(rune_gpu::PurgeableState::NonVolatile);
                }
                return false;
            }
        }
        true
    }

    #[cfg(target_arch = "wasm32")]
    fn set_volatile(&self) -> bool {
        false
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn make_non_volatile(&self) -> bool {
        let mut evicted = Vec::new();
        let intact = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if entries.is_empty() {
                return false;
            }
            if !self.supports_purgeable {
                return true;
            }
            let (mut all_intact, mut any_empty) = (true, false);
            for (_, tex, _) in entries.iter() {
                match tex.set_purgeable(rune_gpu::PurgeableState::NonVolatile) {
                    Some(rune_gpu::PurgeableState::Empty) => {
                        any_empty = true;
                        all_intact = false;
                    }
                    Some(_) => {}
                    None => all_intact = false,
                }
            }
            if any_empty {
                evicted = std::mem::take(&mut *entries);
            }
            all_intact
        };
        let had_evicted = !evicted.is_empty();
        for (_, tex, _) in evicted {
            tex.destroy(self.supports_purgeable);
        }
        if had_evicted {
            self.evict_slot();
        }
        intact
    }

    #[cfg(target_arch = "wasm32")]
    fn make_non_volatile(&self) -> bool {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        !entries.is_empty()
            && entries.iter().all(|(_, tex, _)| tex.is_live())
            && !self.supports_purgeable
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn purge_empty_for_test(&self) -> bool {
        if !self.supports_purgeable {
            return false;
        }
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        !entries.is_empty()
            && entries
                .iter()
                .all(|(_, tex, _)| tex.set_purgeable(rune_gpu::PurgeableState::Empty).is_some())
    }

    #[cfg(target_arch = "wasm32")]
    fn purge_empty_for_test(&self) -> bool {
        false
    }

    fn release(&self) {
        let evicted = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *entries)
        };
        for (_, tex, _) in evicted {
            tex.destroy(self.supports_purgeable);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.evict_slot();
    }
}

/// Disarmable [`GpuHeadControl`] lease sharing an [`OwnedMipGroupControl`].
///
/// Disarming a prior lease right before replacing the coordinator attachment turns the superseded
/// lease's `release` and volatility callbacks into no-ops while real eviction or memory pressure
/// through the active lease releases every mip in the group.
pub(crate) struct OwnedMipGroupLease {
    group: Arc<OwnedMipGroupControl>,
    active: AtomicBool,
}

impl OwnedMipGroupLease {
    pub(crate) fn new(group: Arc<OwnedMipGroupControl>) -> Arc<Self> {
        Arc::new(Self { group, active: AtomicBool::new(true) })
    }

    #[inline]
    pub(crate) fn disarm_for_replace(&self) {
        self.active.store(false, Ordering::Release);
    }
}

impl GpuHeadControl for OwnedMipGroupLease {
    fn set_volatile(&self) -> bool {
        self.active.load(Ordering::Acquire) && self.group.set_volatile()
    }

    fn make_non_volatile(&self) -> bool {
        self.active.load(Ordering::Acquire) && self.group.make_non_volatile()
    }

    fn purge_empty_for_test(&self) -> bool {
        self.active.load(Ordering::Acquire) && self.group.purge_empty_for_test()
    }

    fn release(&self) {
        if self.active.swap(false, Ordering::AcqRel) {
            self.group.release();
        }
    }
}

impl Renderer {
    /// Upserts `texture` into the shared [`OwnedMipGroupControl`] for `(source_id, generation)`,
    /// disarms any prior lease before replacement, and attaches a fresh lease with the summed
    /// logical byte count across all grouped mips.
    pub(crate) fn attach_owned_mip_head_control(
        &mut self,
        device: &rune_gpu::Device,
        images: &ImageAtlas,
        source_id: u64,
        generation: u64,
        mip_level: u32,
        texture: rune_gpu::Texture,
    ) {
        let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
        let logical_bytes = crate::residency::texture_logical_bytes(&texture);
        let group_key = (source_id, generation);
        let (group, old_lease) = match self.uploads.block_images.owned_head_groups.get(&group_key) {
            Some((group, lease)) => (Arc::clone(group), Some(Arc::clone(lease))),
            None => (OwnedMipGroupControl::new(supports_purgeable), None),
        };
        let total_bytes = group.upsert_mip(mip_level, texture, logical_bytes);
        let new_lease = OwnedMipGroupLease::new(Arc::clone(&group));
        self.uploads
            .block_images
            .owned_head_groups
            .insert(group_key, (group, Arc::clone(&new_lease)));
        if let Some(old) = old_lease {
            old.disarm_for_replace();
        }
        images.attach_budget_head_control(
            source_id,
            generation,
            total_bytes,
            new_lease,
            supports_purgeable,
        );
    }
}
