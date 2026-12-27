//! Persistently mapped Vulkan upload ring (`UploadRing`) with external-owner-safe slab reuse
//! and submission pinning.

use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;
use core::sync::atomic::{Ordering, fence};
use std::sync::{Arc, Mutex};

use rune_alloc::SmallBuf;

use crate::vulkan::allocator::{
    AllocationKind, MemoryClass, VulkanAllocation, VulkanAllocator, align_up,
};
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{VulkanError, lock_unpoison, try_lock_unpoison};

/// Initial pooled upload slab capacity (`256 KiB`).
pub(super) const BASE_SLAB_BYTES: u64 = 256 * 1024;
/// Maximum pooled upload slab capacity (`2 MiB`); larger uploads use dedicated oversized slabs.
pub(super) const MAX_SLAB_BYTES: u64 = 2 * 1024 * 1024;
/// Pooled-vs-oversized threshold preserved for callers sizing batched pending writes (`2 MiB`).
pub(crate) const UPLOAD_SLAB_SIZE: u64 = MAX_SLAB_BYTES;
#[cfg(target_os = "android")]
const MAX_IDLE_UPLOAD_SLABS: usize = 1;
#[cfg(not(target_os = "android"))]
const MAX_IDLE_UPLOAD_SLABS: usize = 3;
/// Stack-inline capacity for unique upload slabs pinned by a single `vkQueueSubmit`.
pub(crate) const INLINE_PIN_SLABS: usize = 8;
/// Stack-inline capacity for retired upload slabs destroyed outside `UploadRing::state`.
const INLINE_RETIRED_SLABS: usize = 4;

/// Returns the next power-of-two pooled slab capacity in `BASE_SLAB_BYTES..=MAX_SLAB_BYTES`
/// covering `needed` and doubling `prev_cap` on same-frame spill without overflowing.
pub(super) const fn slab_capacity_for(needed: u64, prev_cap: u64) -> u64 {
    let floor = if needed > BASE_SLAB_BYTES { needed } else { BASE_SLAB_BYTES };
    let grown = prev_cap.saturating_mul(2);
    let target = if grown > floor { grown } else { floor };
    if target >= MAX_SLAB_BYTES {
        return MAX_SLAB_BYTES;
    }
    match target.checked_next_power_of_two() {
        Some(pow2) if pow2 < MAX_SLAB_BYTES => pow2,
        _ => MAX_SLAB_BYTES,
    }
}

/// Advances `high_water` monotonically to cover `end` and returns the newly exposed
/// `[start, end)` byte range to zero (empty when `end <= *high_water`).
#[inline]
fn advance_high_water(high_water: &mut u64, end: u64) -> (u64, u64) {
    let start = *high_water;
    if end > start {
        *high_water = end;
        (start, end)
    } else {
        (start, start)
    }
}

#[derive(Default)]
struct UploadSlabMeta {
    cursor: u64,
    /// Highest byte offset initialized on this slab; monotonic across cursor resets.
    high_water: u64,
    active_leases: u32,
    pinned_submissions: u32,
}

/// Shared upload slab without any back-reference to `VulkanDeviceShared` (zero `Arc` cycle).
pub struct UploadSlab {
    pub(crate) id: u64,
    pub(crate) buffer: vk::Buffer,
    pub(crate) allocation: Mutex<Option<VulkanAllocation>>,
    pub(crate) size: u64,
    pub(crate) oversized: bool,
    meta: Mutex<UploadSlabMeta>,
}

// SAFETY: `UploadSlab` owns a unique persistently mapped `vk::Buffer` + `VulkanAllocation`.
unsafe impl Send for UploadSlab {}
// SAFETY: All interior state is synchronized by `Mutex`; disjoint mapped slices are carved
// exclusively by advancing `cursor` and kept alive via `active_leases`, `pinned_submissions`,
// and external `Arc<UploadSlab>` ownership (`UploadRef`, `UploadSliceGuard`, `EncoderUses`,
// and `RetainedObject::UploadSlabPin`).
unsafe impl Sync for UploadSlab {}

/// Returns `true` iff `slab` has zero active CPU write leases, zero pinned submissions, and no
/// external `Arc<UploadSlab>` owners beyond `UploadRingState::slabs` plus `extra_ring_refs`
/// (`0` in `alloc_slice`, or `1` for the caller's retiring pin handle in `unpin_slab`).
///
/// The caller MUST hold both `UploadRing::state` and `slab.meta`. Because no `Weak<UploadSlab>`
/// exists and `alloc_slice` clones `Arc<UploadSlab>` while holding `UploadRing::state`, a
/// strong count `<= 1 + extra_ring_refs` cannot be incremented by another thread before
/// `UploadRing::state` is unlocked. The trailing `Acquire` fence pairs with the `Release`
/// decrement in the last external `Arc::drop` so prior writes and flushes happen-before cursor
/// reset or raw Vulkan destruction.
fn is_slab_idle(slab: &Arc<UploadSlab>, meta: &UploadSlabMeta, extra_ring_refs: usize) -> bool {
    if meta.active_leases != 0 || meta.pinned_submissions != 0 {
        return false;
    }
    if Arc::strong_count(slab) <= 1usize.saturating_add(extra_ring_refs) {
        fence(Ordering::Acquire);
        true
    } else {
        false
    }
}

impl UploadSlab {
    pub(crate) fn pin_for_submit(&self) {
        let mut m = lock_unpoison(&self.meta);
        m.pinned_submissions = m.pinned_submissions.saturating_add(1);
    }

    pub(crate) fn destroy_raw(&self, raw: &vk::Device, allocator: &VulkanAllocator) {
        let alloc = lock_unpoison(&self.allocation).take();
        if let Some(alloc) = alloc {
            // SAFETY: slab has zero active leases/pins/external owners, or device is shutting down after idle wait.
            unsafe { raw.destroy_buffer(self.buffer) };
            // SAFETY: `alloc` was created from `allocator` on live `raw`.
            unsafe { allocator.free(raw, alloc) };
        }
    }
}

/// Reference to a suballocated slice inside a persistently mapped `UploadRing` slab.
///
/// Retains its `Arc<UploadSlab>` so unsubmitted encoders and in-flight command buffers copying
/// from it keep the exact slab and its cursor live until GPU completion (or drop).
#[derive(Clone)]
pub struct UploadRef {
    pub(crate) slab: Arc<UploadSlab>,
    pub slab_id: u64,
    pub buffer: vk::Buffer,
    pub offset: u64,
    pub size: u64,
}

/// RAII write guard for a suballocated slice in a persistently mapped `UploadRing` slab.
///
/// Pins `active_leases` (and holds an `Arc<UploadSlab>`) so `unpin_slab` / `alloc_slice` can
/// never reset or free the slab while this guard is alive, and flushes non-coherent host memory
/// with atom alignment (P1-6).
pub struct UploadSliceGuard<'a> {
    raw: &'a vk::Device,
    allocator: &'a VulkanAllocator,
    slab: Arc<UploadSlab>,
    rel_offset: u64,
    flushed: bool,
    slice: &'a mut [u8],
}

impl UploadSliceGuard<'_> {
    /// Explicitly flushes non-coherent host memory and propagates any Vulkan error (P1-6).
    pub fn flush(mut self) -> Result<(), VulkanError> {
        self.flush_inner()
    }

    fn flush_inner(&mut self) -> Result<(), VulkanError> {
        if self.flushed {
            return Ok(());
        }
        self.flushed = true;
        if let Some(ref alloc) = *lock_unpoison(&self.slab.allocation) {
            // SAFETY: `self.raw` owns the persistently mapped upload slab `alloc`.
            unsafe {
                self.allocator.flush_range(
                    self.raw,
                    alloc,
                    self.rel_offset,
                    self.slice.len() as u64,
                )
            }?;
        }
        Ok(())
    }
}

impl Deref for UploadSliceGuard<'_> {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        self.slice
    }
}

impl DerefMut for UploadSliceGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.slice
    }
}

impl Drop for UploadSliceGuard<'_> {
    fn drop(&mut self) {
        self.flush_inner().ok();
        let mut m = lock_unpoison(&self.slab.meta);
        m.active_leases = m.active_leases.saturating_sub(1);
    }
}

/// Outcome flags returned by a non-blocking [`UploadRing::trim_to`] pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::vulkan) struct UploadTrimOutcome {
    pub(crate) contended: bool,
    pub(crate) has_pinned: bool,
}

struct UploadRingState {
    next_id: u64,
    slabs: Vec<Arc<UploadSlab>>,
}

/// Persistently mapped CPU-to-GPU upload ring with lease- and owner-safe submission pinning.
pub struct UploadRing {
    state: Mutex<UploadRingState>,
}

impl Default for UploadRing {
    fn default() -> Self {
        Self::new()
    }
}

impl UploadRing {
    #[must_use]
    pub fn new() -> Self {
        Self { state: Mutex::new(UploadRingState { next_id: 1, slabs: Vec::new() }) }
    }

    pub fn alloc_slice<'a>(
        &'a self,
        raw: &'a vk::Device,
        allocator: &'a VulkanAllocator,
        size: u64,
        align: u64,
    ) -> Result<(UploadRef, UploadSliceGuard<'a>), VulkanError> {
        let (slice_len, align) = validate_upload_slice_request(size, align)?;

        let mut dead: SmallBuf<Arc<UploadSlab>, INLINE_RETIRED_SLABS> = SmallBuf::new();
        let mut reused: Option<(Arc<UploadSlab>, NonNull<u8>, u64, usize, usize)> = None;
        let mut reuse_err: Option<VulkanError> = None;
        let mut prev_cap = 0u64;
        {
            let mut state = lock_unpoison(&self.state);
            let mut idle_standard = 0usize;
            let mut idx = 0;
            while idx < state.slabs.len() {
                let (remove, picked, err, active_cap) = {
                    let slab = &state.slabs[idx];
                    let mut meta = lock_unpoison(&slab.meta);
                    let idle = is_slab_idle(slab, &meta, 0);
                    if slab.oversized {
                        (idle, None, None, 0)
                    } else {
                        if idle && meta.cursor > 0 {
                            meta.cursor = 0;
                        }
                        let mut picked = None;
                        let mut err = None;
                        if reused.is_none()
                            && reuse_err.is_none()
                            && size <= MAX_SLAB_BYTES
                            && align_up(meta.cursor, align)
                                .and_then(|a| a.checked_add(size))
                                .is_some_and(|end| end <= slab.size)
                        {
                            let atom = allocator.non_coherent_atom_size();
                            let alloc_guard = lock_unpoison(&slab.allocation);
                            match alloc_guard.as_ref() {
                                None => err = Some(VulkanError::OutOfMemory),
                                Some(alloc) => {
                                    if let Some((eff_align, reserved)) = aligned_upload_reservation(
                                        size,
                                        align,
                                        alloc.is_coherent(),
                                        atom,
                                    ) && let Some(aligned) = align_up(meta.cursor, eff_align)
                                        && let Some(end) = aligned.checked_add(reserved)
                                        && end <= slab.size
                                    {
                                        if let Some(ptr) = alloc.mapped_ptr() {
                                            let (z_start, z_end) =
                                                advance_high_water(&mut meta.high_water, end);
                                            meta.cursor = end;
                                            meta.active_leases = meta.active_leases.saturating_add(1);
                                            picked = Some((
                                                Arc::clone(slab),
                                                ptr,
                                                aligned,
                                                z_start as usize,
                                                z_end as usize,
                                            ));
                                        } else {
                                            err = Some(VulkanError::OutOfMemory);
                                        }
                                    }
                                }
                            }
                        }
                        let active_cap =
                            if !idle && meta.pinned_submissions == 0 { slab.size } else { 0 };
                        let drop_excess = if picked.is_none() && idle {
                            idle_standard += 1;
                            idle_standard > MAX_IDLE_UPLOAD_SLABS
                        } else {
                            false
                        };
                        (drop_excess, picked, err, active_cap)
                    }
                };
                prev_cap = prev_cap.max(active_cap);
                if picked.is_some() {
                    reused = picked;
                }
                if err.is_some() {
                    reuse_err = err;
                }
                if remove {
                    dead.push(state.slabs.swap_remove(idx));
                } else {
                    idx += 1;
                }
            }
        }
        for slab in dead {
            slab.destroy_raw(raw, allocator);
        }
        if let Some(err) = reuse_err {
            return Err(err);
        }
        let (slab, ptr, aligned, zero_start, zero_end) = if let Some(hit) = reused {
            hit
        } else {
            // Allocate fresh slab outside ring mutex.
            let atom = allocator.non_coherent_atom_size();
            let (_, worst_reserved) = aligned_upload_reservation(size, align, false, atom)
                .ok_or(VulkanError::OutOfMemory)?;
            let oversized = worst_reserved > MAX_SLAB_BYTES;
            let slab_size = if oversized {
                worst_reserved
            } else {
                slab_capacity_for(worst_reserved, prev_cap)
            };
            let buf_info = vk::BufferCreateInfo {
                size: slab_size,
                usage: vk::BufferUsageFlags::TRANSFER_SRC,
                sharing_mode: vk::SharingMode::EXCLUSIVE,
                ..Default::default()
            };
            // SAFETY: `buf_info` has positive size and `TRANSFER_SRC` usage.
            let buffer = unsafe { raw.create_buffer(&buf_info) }
                .map_err(|e| VulkanError::from_vk("vkCreateBuffer(upload_slab)", e))?;
            // SAFETY: `buffer` is a live `VkBuffer` on `raw`.
            let mut reqs = unsafe { raw.get_buffer_memory_requirements(buffer) };
            let is_coherent_hint = allocator
                .find_memory_type(reqs.memory_type_bits, MemoryClass::HostUpload)
                .is_none_or(|(_, coh)| coh);
            if !is_coherent_hint && atom > 1 {
                let Some(step) = atom.checked_next_power_of_two() else {
                    // SAFETY: destroy unbound buffer on alignment overflow.
                    unsafe { raw.destroy_buffer(buffer) };
                    return Err(VulkanError::OutOfMemory);
                };
                // Keep `reqs.size` verbatim for `VkMemoryDedicatedAllocateInfo` exact-size parity;
                // only align pooled placement (`slab_size` is already a multiple of `step`, so
                // flushes stay within `[0..slab_size)` or clamp to `VK_WHOLE_SIZE` on dedicated
                // memory).
                reqs.alignment = reqs.alignment.max(step);
            }
            // SAFETY: `raw` owns `allocator` and `buffer`.
            let allocation = match unsafe {
                allocator.allocate(
                    raw,
                    reqs,
                    MemoryClass::HostUpload,
                    AllocationKind::Buffer(buffer),
                )
            } {
                Ok(a) => a,
                Err(err) => {
                    // SAFETY: destroy unbound buffer on error.
                    unsafe { raw.destroy_buffer(buffer) };
                    return Err(err);
                }
            };
            // SAFETY: `allocation` satisfies `reqs` for `buffer`.
            let bind_res = unsafe {
                raw.bind_buffer_memory(buffer, allocation.memory(), allocation.offset())
            };
            if let Err(err) = bind_res {
                // SAFETY: destroy unbound buffer before freeing memory.
                unsafe { raw.destroy_buffer(buffer) };
                // SAFETY: `allocation` came from `allocator` on live `raw`.
                unsafe { allocator.free(raw, allocation) };
                return Err(VulkanError::from_vk("vkBindBufferMemory(upload_slab)", err));
            }
            let Some(ptr) = allocation.mapped_ptr() else {
                // SAFETY: `buffer` has not been published; destroy it before freeing `allocation`.
                unsafe { raw.destroy_buffer(buffer) };
                // SAFETY: `allocation` came from `allocator` on live `raw`.
                unsafe { allocator.free(raw, allocation) };
                return Err(VulkanError::OutOfMemory);
            };
            let Some((_, reserved)) = usize::try_from(slab_size)
                .ok()
                .filter(|&n| n <= isize::MAX as usize)
                .and_then(|_| {
                    aligned_upload_reservation(size, align, allocation.is_coherent(), atom)
                })
                .filter(|&(_, reserved)| reserved <= slab_size)
            else {
                // SAFETY: `buffer` and `allocation` have not been published yet.
                unsafe {
                    raw.destroy_buffer(buffer);
                    allocator.free(raw, allocation);
                }
                return Err(VulkanError::OutOfMemory);
            };
            let slab = {
                let mut state = lock_unpoison(&self.state);
                let id = state.next_id;
                state.next_id += 1;
                let slab = Arc::new(UploadSlab {
                    id,
                    buffer,
                    allocation: Mutex::new(Some(allocation)),
                    size: slab_size,
                    oversized,
                    meta: Mutex::new(UploadSlabMeta {
                        cursor: reserved,
                        high_water: reserved,
                        active_leases: 1,
                        pinned_submissions: 0,
                    }),
                });
                state.slabs.push(Arc::clone(&slab));
                slab
            };
            (slab, ptr, 0u64, 0usize, reserved as usize)
        };

        // SAFETY: `ptr` points to `slab.size` (`<= isize::MAX`) persistently mapped bytes pinned
        // by `active_leases > 0` plus external `Arc<UploadSlab>` ownership. Fresh
        // `vkAllocateMemory` pages are uninitialized; `[zero_start..zero_end)` (`<= slab.size`)
        // is the atom-aligned, strictly monotonic tail claimed exclusively by this lease, and
        // `[aligned..aligned + size)` lies within `[0..high_water)` so the returned `&mut [u8]`
        // is disjoint and fully initialized without faulting untouched pages.
        let slice = unsafe {
            if zero_end > zero_start {
                core::ptr::write_bytes(ptr.as_ptr().add(zero_start), 0, zero_end - zero_start);
            }
            core::slice::from_raw_parts_mut(ptr.as_ptr().add(aligned as usize), slice_len)
        };
        Ok((
            UploadRef {
                slab: Arc::clone(&slab),
                slab_id: slab.id,
                buffer: slab.buffer,
                offset: aligned,
                size,
            },
            UploadSliceGuard { raw, allocator, slab, rel_offset: aligned, flushed: false, slice },
        ))
    }

    /// Pins strictly the unique slabs referenced in `extra_slabs` for an imminent `vkQueueSubmit`.
    ///
    /// Unrelated slabs with unsubmitted uploads are left untouched so another submission cannot
    /// steal, reset, or destroy them when that unrelated submission finishes.
    pub(crate) fn seal_pending_pins(&self, extra_slabs: &[Arc<UploadSlab>]) -> Vec<Arc<UploadSlab>> {
        self.seal_pending_pins_iter(extra_slabs).into_vec()
    }

    /// Iterator-fed inline-buffered variant of [`Self::seal_pending_pins`] avoiding heap
    /// allocation when `<= INLINE_PIN_SLABS` unique slabs are referenced.
    pub(crate) fn seal_pending_pins_iter<'a, I>(
        &self,
        extra_slabs: I,
    ) -> SmallBuf<Arc<UploadSlab>, INLINE_PIN_SLABS>
    where
        I: IntoIterator<Item = &'a Arc<UploadSlab>>,
    {
        let mut pinned: SmallBuf<Arc<UploadSlab>, INLINE_PIN_SLABS> = SmallBuf::new();
        for slab in extra_slabs {
            if !pinned.iter().any(|p| Arc::ptr_eq(p, slab)) {
                slab.pin_for_submit();
                pinned.push(Arc::clone(slab));
            }
        }
        pinned
    }

    /// Releases one submission pin on `slab` after GPU completion.
    ///
    /// Never resets or frees a slab while `active_leases > 0`, `pinned_submissions > 0`, or any
    /// external `Arc<UploadSlab>` owner remains. The caller must pass `slab` solely as its
    /// retiring submission-pin handle and must not clone it or access its raw Vulkan buffer
    /// afterward.
    pub(crate) fn unpin_slab(
        &self,
        raw: &vk::Device,
        allocator: &VulkanAllocator,
        slab: &Arc<UploadSlab>,
    ) {
        let to_destroy: SmallBuf<Arc<UploadSlab>, INLINE_RETIRED_SLABS> = {
            let mut state = lock_unpoison(&self.state);
            {
                let mut m = lock_unpoison(&slab.meta);
                m.pinned_submissions = m.pinned_submissions.saturating_sub(1);
            }
            let mut drop_list = SmallBuf::new();
            let mut idle_standard = 0usize;
            let mut idx = 0;
            while idx < state.slabs.len() {
                let remove = {
                    let s = &state.slabs[idx];
                    let extra = usize::from(Arc::ptr_eq(s, slab));
                    let mut m = lock_unpoison(&s.meta);
                    if is_slab_idle(s, &m, extra) {
                        if s.oversized {
                            true
                        } else {
                            m.cursor = 0;
                            idle_standard += 1;
                            idle_standard > MAX_IDLE_UPLOAD_SLABS
                        }
                    } else {
                        false
                    }
                };
                if remove {
                    drop_list.push(state.slabs.swap_remove(idx));
                } else {
                    idx += 1;
                }
            }
            drop_list
        };
        for dead in to_destroy {
            dead.destroy_raw(raw, allocator);
        }
    }

    /// Removes idle oversized or grown (`> BASE_SLAB_BYTES`) slabs and excess idle base-size slabs
    /// beyond `retain` without blocking on `self.state` or `slab.meta`, returning them for
    /// [`UploadSlab::destroy_raw`] strictly outside both mutexes.
    ///
    /// Callers must destroy every returned slab even when `outcome.contended` is `true`, because
    /// `UploadSlab` holds no `VkDevice` back-reference.
    pub(in crate::vulkan) fn take_idle_for_trim(
        &self,
        retain: usize,
    ) -> (SmallBuf<Arc<UploadSlab>, INLINE_RETIRED_SLABS>, UploadTrimOutcome) {
        let mut to_destroy: SmallBuf<Arc<UploadSlab>, INLINE_RETIRED_SLABS> = SmallBuf::new();
        let mut outcome = UploadTrimOutcome::default();
        let Some(mut state) = try_lock_unpoison(&self.state) else {
            outcome.contended = true;
            return (to_destroy, outcome);
        };
        let mut idle_standard = 0usize;
        let mut idx = 0;
        while idx < state.slabs.len() {
            let remove = {
                let slab = &state.slabs[idx];
                match try_lock_unpoison(&slab.meta) {
                    Some(mut meta) => {
                        if is_slab_idle(slab, &meta, 0) {
                            if slab.oversized || slab.size > BASE_SLAB_BYTES {
                                true
                            } else {
                                meta.cursor = 0;
                                idle_standard += 1;
                                idle_standard > retain
                            }
                        } else {
                            outcome.has_pinned |= meta.pinned_submissions != 0;
                            false
                        }
                    }
                    None => {
                        outcome.contended = true;
                        false
                    }
                }
            };
            if remove {
                to_destroy.push(state.slabs.swap_remove(idx));
            } else {
                idx += 1;
            }
        }
        if state.slabs.is_empty() {
            state.slabs.shrink_to_fit();
        }
        (to_destroy, outcome)
    }

    /// Trims idle oversized or grown (`> BASE_SLAB_BYTES`) slabs and excess idle base-size slabs
    /// beyond `retain` without blocking on `self.state` or `slab.meta`, destroying removed Vulkan
    /// handles strictly outside locks.
    pub(in crate::vulkan) fn trim_to(
        &self,
        raw: &vk::Device,
        allocator: &VulkanAllocator,
        retain: usize,
    ) -> UploadTrimOutcome {
        let (to_destroy, outcome) = self.take_idle_for_trim(retain);
        for dead in to_destroy {
            dead.destroy_raw(raw, allocator);
        }
        outcome
    }

    pub(crate) fn destroy_all(&self, raw: &vk::Device, allocator: &VulkanAllocator) {
        let slabs = core::mem::take(&mut lock_unpoison(&self.state).slabs);
        for slab in slabs {
            slab.destroy_raw(raw, allocator);
        }
    }

    #[must_use]
    pub fn live_slab_count(&self) -> usize {
        lock_unpoison(&self.state).slabs.len()
    }
}

/// Computes `(effective_align, reserved_size)` for a validated slice request. Non-coherent slabs
/// round both the slice alignment and reserved span up to `atom` (power of two) so sibling flushes
/// never overlap a `nonCoherentAtomSize` range while callers still receive only `[0..size]`.
pub(crate) fn aligned_upload_reservation(
    size: u64,
    align: u64,
    is_coherent: bool,
    atom: u64,
) -> Option<(u64, u64)> {
    if is_coherent || atom <= 1 {
        return Some((align, size));
    }
    let step = atom.checked_next_power_of_two()?;
    let eff_align = align.max(step);
    let reserved = align_up(size, step)?;
    Some((eff_align, reserved))
}

pub(crate) fn validate_upload_slice_request(
    size: u64,
    align: u64,
) -> Result<(usize, u64), VulkanError> {
    if size == 0 {
        return Err(VulkanError::InvalidArgument("upload slice size must be > 0"));
    }
    let slice_len = usize::try_from(size)
        .ok()
        .filter(|&len| len <= isize::MAX as usize)
        .ok_or(VulkanError::OutOfMemory)?;
    let align = align
        .max(4)
        .checked_next_power_of_two()
        .ok_or(VulkanError::InvalidArgument("upload slice alignment overflow"))?;
    Ok((slice_len, align))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_slab(id: u64) -> Arc<UploadSlab> {
        Arc::new(UploadSlab {
            id,
            buffer: vk::Buffer::from_raw(id),
            allocation: Mutex::new(None),
            size: BASE_SLAB_BYTES,
            oversized: false,
            meta: Mutex::new(UploadSlabMeta::default()),
        })
    }

    impl UploadRing {
        pub(crate) fn push_test_slab(
            &self,
            oversized: bool,
            active_leases: u32,
            pinned_submissions: u32,
        ) -> Arc<UploadSlab> {
            let mut state = lock_unpoison(&self.state);
            let id = state.next_id;
            state.next_id += 1;
            let slab = Arc::new(UploadSlab {
                id,
                buffer: vk::Buffer::from_raw(id),
                allocation: Mutex::new(None),
                size: if oversized { MAX_SLAB_BYTES + 256 } else { BASE_SLAB_BYTES },
                oversized,
                meta: Mutex::new(UploadSlabMeta {
                    cursor: 64,
                    high_water: 64,
                    active_leases,
                    pinned_submissions,
                }),
            });
            state.slabs.push(Arc::clone(&slab));
            slab
        }

        pub(crate) fn with_locked_state_for_test<R>(&self, f: impl FnOnce() -> R) -> R {
            let _guard = lock_unpoison(&self.state);
            f()
        }
    }

    impl UploadSlab {
        pub(crate) fn test_cursor(&self) -> u64 { lock_unpoison(&self.meta).cursor }

        pub(crate) fn with_locked_meta_for_test<R>(&self, f: impl FnOnce() -> R) -> R {
            let _guard = lock_unpoison(&self.meta);
            f()
        }
    }

    #[test]
    fn seal_pending_pins_dedups_and_spills_past_inline_cap() {
        let ring = UploadRing::new();
        assert!(ring.seal_pending_pins_iter(core::iter::empty()).is_empty());

        let slabs: Vec<Arc<UploadSlab>> = (1..=10).map(fake_slab).collect();
        let mut inline_in: SmallBuf<Arc<UploadSlab>, INLINE_PIN_SLABS> = SmallBuf::new();
        for slab in &slabs[..8] {
            inline_in.push(Arc::clone(slab));
        }
        assert!(!inline_in.spilled());
        // Duplicates spill the input buffer while the 8 unique pinned slabs stay inline.
        inline_in.extend([Arc::clone(&slabs[0]), Arc::clone(&slabs[7])]);
        assert!(inline_in.spilled());
        let inline_out = ring.seal_pending_pins_iter(&inline_in);
        assert!(!inline_out.spilled());
        assert_eq!(inline_out.len(), 8);
        for (i, slab) in inline_out.iter().enumerate() {
            assert_eq!(slab.id, (i + 1) as u64);
            assert_eq!(lock_unpoison(&slab.meta).pinned_submissions, 1);
        }

        let spill_in: Vec<Arc<UploadSlab>> = slabs
            .iter()
            .cloned()
            .chain([Arc::clone(&slabs[2]), Arc::clone(&slabs[9])])
            .collect();
        let spill_out = ring.seal_pending_pins_iter(&spill_in);
        assert!(spill_out.spilled());
        let spill_ids: Vec<u64> = spill_out.iter().map(|s| s.id).collect();
        let slice_ids: Vec<u64> =
            ring.seal_pending_pins(&spill_in).into_iter().map(|s| s.id).collect();
        assert_eq!(spill_ids, (1..=10).collect::<Vec<_>>());
        assert_eq!(slice_ids, spill_ids);
        assert_eq!(lock_unpoison(&slabs[2].meta).pinned_submissions, 3);
        assert_eq!(lock_unpoison(&slabs[9].meta).pinned_submissions, 2);
    }

    #[test]
    fn retired_slab_scratch_stays_inline_up_to_cap_and_spills() {
        let mut dead: SmallBuf<Arc<UploadSlab>, INLINE_RETIRED_SLABS> = SmallBuf::new();
        for id in 1..=INLINE_RETIRED_SLABS as u64 {
            dead.push(fake_slab(id));
        }
        assert!(!dead.spilled());
        dead.push(fake_slab((INLINE_RETIRED_SLABS + 1) as u64));
        assert!(dead.spilled());
        let ids: Vec<u64> = dead.into_iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5]);
    }
}

#[cfg(test)]
#[path = "upload_ring_tests.rs"]
mod upload_ring_tests;
