//! Fence-retired, bump-allocated staging upload ring for Rune's native Apple Metal backend.
//!
//! Splits pure, safe slab planning ([`RingSlabPlan`]) from the thread-safe `BufferRaw` wrapper
//! ([`MetalUploadRing`]). Slabs are `MTLResourceOptions::StorageModeShared` buffers starting at
//! [`BASE_SLAB_BYTES`] (`256 KiB`), growing geometrically up to [`RING_MAX_SLICE`] (`2 MiB`) and
//! clamped to `MTLDevice::max_buffer_length`.
//!
//! Lock ordering: `TrimState::scan_lock` -> `Shared::state` -> `MetalUploadRing::inner` (strict
//! leaf lock). Metal buffer allocation (`BufferRaw::new`) and release (`autoreleasepool(|| drop)`)
//! always execute outside `inner`.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};

use rune_core::sync::Mutex;
use rune_objc::autoreleasepool;

use super::Shared;
use super::resource::{BufferRaw, MappedRange};

/// Default steady-frame staging slab capacity (`256 KiB`).
pub(super) const BASE_SLAB_BYTES: u64 = 256 * 1024;
/// Largest single staging slice served from the ring (`2 MiB`); larger uploads use a standalone
/// `BufferRaw` so one-off bursts do not linger in the ring.
pub(super) const RING_MAX_SLICE: u64 = 2 * 1024 * 1024;
/// Minimum slice alignment (`16 B` covers `COPY_BUFFER_ALIGNMENT`, depth/stencil copies,
/// `Rgba32Float`, and `BC`/`ASTC` texel-block `sourceOffset` rules on Metal).
pub(super) const MIN_SLICE_ALIGN: u64 = 16;
/// Maximum standard (`<= BASE_SLAB_BYTES`) idle slabs retained across soft trims.
pub(super) const SOFT_TRIM_RETAIN_SLABS: usize = 1;
const FREE_QUEUE_SHRINK_CAP: usize = 4;

/// Normalizes `align` to a power of two of at least [`MIN_SLICE_ALIGN`], or `None` on overflow.
pub(super) const fn normalize_align(align: u64) -> Option<u64> {
    let min = if align < MIN_SLICE_ALIGN { MIN_SLICE_ALIGN } else { align };
    min.checked_next_power_of_two()
}

/// Rounds `value` up to a multiple of power-of-two `align`, or `None` on overflow.
pub(super) const fn align_up(value: u64, align: u64) -> Option<u64> {
    match value.checked_add(align - 1) { Some(v) => Some(v & !(align - 1)), None => None }
}

/// Computes the slab capacity for a single `len`-byte upload bounded by `max_buffer_length` and
/// `isize::MAX` (`BASE_SLAB_BYTES` for normal writes, next power of two for larger ones).
pub(super) fn slab_capacity_for(len: u64, max_buffer_length: u64) -> Option<u64> {
    let cap = max_buffer_length.min(isize::MAX as u64);
    if len == 0 || len > cap { return None; }
    let desired = if len <= BASE_SLAB_BYTES { BASE_SLAB_BYTES } else { len.checked_next_power_of_two().unwrap_or(cap) };
    let size = desired.min(cap).max(len).max(4);
    if size > cap { return None; }
    usize::try_from(size).ok()?;
    Some(size)
}

/// Snapshot of ring slab occupancy and lease counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RingStats {
    pub(super) active_slabs: usize,
    pub(super) in_flight_slabs: usize,
    pub(super) free_slabs: usize,
    pub(super) active_cursor: u64,
    pub(super) active_leases: u32,
    pub(super) has_unsealed: bool,
    pub(super) total_bytes: u64,
}

/// Suballocated slice location plus the leading byte count requiring zero-initialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LeaseSpan {
    pub(super) slab_id: u64,
    pub(super) offset: u64,
    /// Leading bytes (`<= len`) overlapping previously leased storage (`< high_water`) that
    /// must be zeroed before exposing the slice to `Queue::write_buffer_with` callers.
    pub(super) zero_len: u64,
}

#[derive(Debug)]
struct SlabEntry<T> {
    id: u64,
    size: u64,
    cursor: u64,
    /// Highest byte offset ever leased on this slab; monotonic across reclaim and recycle.
    high_water: u64,
    active_leases: u32,
    dirty_unsubmitted: bool,
    last_submit_serial: u64,
    backing: T,
}

impl<T> SlabEntry<T> {
    const fn is_oversized(&self) -> bool { self.size > BASE_SLAB_BYTES }
    const fn is_completely_idle(&self) -> bool { self.active_leases == 0 && !self.dirty_unsubmitted }

    fn try_bump(&mut self, len: u64, align: u64) -> Option<(u64, u64)> {
        let offset = align_up(self.cursor, align)?;
        let end = offset.checked_add(len)?;
        if end > self.size { return None; }
        let next_leases = self.active_leases.checked_add(1)?;
        let zero_len = self.high_water.saturating_sub(offset).min(len);
        if end > self.high_water { self.high_water = end; }
        self.cursor = end;
        self.active_leases = next_leases;
        Some((offset, zero_len))
    }
}

/// Pure, safe staging-ring planner over arbitrary backing handles `T`.
///
/// Tracks one bump-allocated `active` slab, an `in_flight` queue of sealed or displaced slabs
/// waiting on active CPU leases or GPU completion, and a `free` queue of zero-cursor idle slabs.
/// A slab never rewinds below an active lease or encoded slice and never recycles while
/// `active_leases > 0`, `dirty_unsubmitted`, or `last_submit_serial > completed_serial`.
#[derive(Debug)]
pub(super) struct RingSlabPlan<T> {
    next_id: u64,
    active: Option<SlabEntry<T>>,
    in_flight: VecDeque<SlabEntry<T>>,
    free: VecDeque<SlabEntry<T>>,
    total_active_leases: u32,
}

impl<T> RingSlabPlan<T> {
    pub(super) const fn new() -> Self {
        Self { next_id: 1, active: None, in_flight: VecDeque::new(), free: VecDeque::new(), total_active_leases: 0 }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn shelve_active(&mut self) {
        let Some(mut prev) = self.active.take() else { return; };
        if prev.is_completely_idle() {
            prev.cursor = 0;
            self.free.push_back(prev);
        } else {
            self.in_flight.push_back(prev);
        }
    }

    /// Bumps an aligned `[offset, offset + len)` slice from `active` or the smallest fitting
    /// `free` slab, incrementing `active_leases` on success.
    pub(super) fn try_lease(&mut self, len: u64, align: u64) -> Option<(LeaseSpan, &T)> {
        let align = normalize_align(align)?;
        if len == 0 { return None; }
        let next_total = self.total_active_leases.checked_add(1)?;
        let active_fit = self.active.as_mut().and_then(|active| {
            if active.is_completely_idle() && active.cursor > 0 { active.cursor = 0; }
            active.try_bump(len, align).map(|(offset, zero_len)| LeaseSpan { slab_id: active.id, offset, zero_len })
        });
        if let Some(span) = active_fit {
            self.total_active_leases = next_total;
            return Some((span, &self.active.as_ref()?.backing));
        }
        let pos = self.free.iter().enumerate()
            .filter(|(_, slab)| slab.size >= len)
            .min_by_key(|(_, slab)| slab.size)
            .map(|(idx, _)| idx)?;
        let mut slab = self.free.remove(pos)?;
        let Some((offset, zero_len)) = slab.try_bump(len, align) else {
            self.free.push_front(slab);
            return None;
        };
        self.shelve_active();
        self.total_active_leases = next_total;
        let span = LeaseSpan { slab_id: slab.id, offset, zero_len };
        Some((span, &self.active.insert(slab).backing))
    }

    /// Installs a freshly allocated `size`-byte slab as `active` and leases its leading slice.
    /// Returns `Err(backing)` on rejection so callers drop `backing` outside the lock.
    pub(super) fn install_and_lease(&mut self, size: u64, backing: T, len: u64, align: u64) -> Result<(LeaseSpan, &T), T> {
        let Some(align) = normalize_align(align) else { return Err(backing); };
        if len == 0 { return Err(backing); }
        let Some(next_total) = self.total_active_leases.checked_add(1) else { return Err(backing); };
        let id = self.alloc_id();
        let mut slab = SlabEntry { id, size, cursor: 0, high_water: 0, active_leases: 0, dirty_unsubmitted: false, last_submit_serial: 0, backing };
        let Some((offset, zero_len)) = slab.try_bump(len, align) else { return Err(slab.backing); };
        self.shelve_active();
        self.total_active_leases = next_total;
        Ok((LeaseSpan { slab_id: id, offset, zero_len }, &self.active.insert(slab).backing))
    }

    pub(super) fn find_leased(&self, mut pred: impl FnMut(&T) -> bool) -> Option<(u64, u64, &T)> {
        if let Some(a) = &self.active && a.active_leases > 0 && pred(&a.backing) {
            return Some((a.id, a.size, &a.backing));
        }
        self.in_flight.iter()
            .find(|s| s.active_leases > 0 && pred(&s.backing))
            .map(|s| (s.id, s.size, &s.backing))
    }

    /// Marks `slab_id` as holding unsubmitted GPU blit references (`active` or `in_flight`).
    pub(super) fn mark_encoded(&mut self, slab_id: u64) -> bool {
        if let Some(a) = &mut self.active && a.id == slab_id {
            a.dirty_unsubmitted = true;
            return true;
        }
        for slab in &mut self.in_flight {
            if slab.id == slab_id {
                slab.dirty_unsubmitted = true;
                return true;
            }
        }
        false
    }

    /// Releases a lease. When `!committed`, rewinds a tail-most active cursor and resets an
    /// undirty active slab back to `0` once its last lease drops.
    pub(super) fn release_lease(&mut self, slab_id: u64, offset: u64, len: u64, committed: bool) {
        debug_assert!(self.total_active_leases > 0);
        self.total_active_leases = self.total_active_leases.saturating_sub(1);
        if let Some(active) = &mut self.active && active.id == slab_id {
            debug_assert!(active.active_leases > 0);
            active.active_leases = active.active_leases.saturating_sub(1);
            if !committed {
                if offset.checked_add(len) == Some(active.cursor) { active.cursor = offset; }
                if active.is_completely_idle() { active.cursor = 0; }
            }
            return;
        }
        if let Some(slab) = self.in_flight.iter_mut().find(|s| s.id == slab_id) {
            debug_assert!(slab.active_leases > 0);
            slab.active_leases = slab.active_leases.saturating_sub(1);
        }
    }

    /// Stamps `serial` onto every dirty slab and moves a dirty `active` slab into `in_flight`.
    pub(super) fn seal_pending(&mut self, serial: u64) {
        for slab in &mut self.in_flight {
            if slab.dirty_unsubmitted {
                slab.dirty_unsubmitted = false;
                slab.last_submit_serial = slab.last_submit_serial.max(serial);
            }
        }
        if let Some(mut active) = self.active.take() {
            if active.dirty_unsubmitted {
                active.dirty_unsubmitted = false;
                active.last_submit_serial = active.last_submit_serial.max(serial);
                self.in_flight.push_back(active);
            } else {
                self.active = Some(active);
            }
        }
    }

    /// Moves every `in_flight` slab whose leases, unsubmitted flag, fence serial, and external
    /// ownership predicate (`can_recycle`) are all clear back to `free` with `cursor = 0`.
    pub(super) fn retire_completed(&mut self, completed_serial: u64, mut can_recycle: impl FnMut(&T) -> bool) -> usize {
        let mut retired = 0usize;
        let mut idx = 0usize;
        while idx < self.in_flight.len() {
            let ready = {
                let s = &self.in_flight[idx];
                s.is_completely_idle() && s.last_submit_serial <= completed_serial && can_recycle(&s.backing)
            };
            if ready && let Some(mut slab) = self.in_flight.remove(idx) {
                slab.cursor = 0;
                slab.last_submit_serial = 0;
                self.free.push_back(slab);
                retired += 1;
            } else {
                idx += 1;
            }
        }
        retired
    }

    fn trim_idle_to(&mut self, mut keep_standard: usize, out: &mut Vec<T>) {
        if let Some(active) = self.active.take() {
            if active.is_completely_idle() && (active.is_oversized() || keep_standard == 0) {
                out.push(active.backing);
            } else {
                if active.is_completely_idle() && !active.is_oversized() { keep_standard -= 1; }
                self.active = Some(active);
            }
        }
        let mut idx = 0usize;
        while idx < self.free.len() {
            if !self.free[idx].is_oversized() && keep_standard > 0 {
                keep_standard -= 1;
                idx += 1;
            } else if let Some(slab) = self.free.remove(idx) {
                out.push(slab.backing);
            }
        }
        if self.free.is_empty() && self.free.capacity() > FREE_QUEUE_SHRINK_CAP {
            self.free.shrink_to_fit();
        }
    }

    /// Drops idle oversized slabs (`> BASE_SLAB_BYTES`) and excess idle standard slabs beyond
    /// [`SOFT_TRIM_RETAIN_SLABS`] into `out`.
    pub(super) fn soft_trim(&mut self, out: &mut Vec<T>) { self.trim_idle_to(SOFT_TRIM_RETAIN_SLABS, out); }

    /// Drops every idle slab (across both `active` and `free`) into `out` for full rest.
    pub(super) fn clear(&mut self, out: &mut Vec<T>) { self.trim_idle_to(0, out); }

    pub(super) fn has_unsealed(&self) -> bool {
        self.active.as_ref().is_some_and(|s| s.dirty_unsubmitted) || self.in_flight.iter().any(|s| s.dirty_unsubmitted)
    }
    pub(super) fn has_in_flight(&self) -> bool { !self.in_flight.is_empty() }
    pub(super) fn has_any_slabs(&self) -> bool { self.active.is_some() || !self.in_flight.is_empty() || !self.free.is_empty() }
    pub(super) fn total_active_leases(&self) -> u32 { self.total_active_leases }

    pub(super) fn needs_soft_trim(&self) -> bool {
        let mut idle_standard = 0usize;
        if let Some(a) = &self.active && a.is_completely_idle() {
            if a.is_oversized() { return true; }
            idle_standard += 1;
        }
        for slab in &self.free {
            if slab.is_oversized() { return true; }
            idle_standard += 1;
        }
        idle_standard > SOFT_TRIM_RETAIN_SLABS
    }

    pub(super) fn stats(&self) -> RingStats {
        let active_bytes = self.active.as_ref().map_or(0, |s| s.size);
        let in_flight_bytes: u64 = self.in_flight.iter().map(|s| s.size).sum();
        let free_bytes: u64 = self.free.iter().map(|s| s.size).sum();
        RingStats {
            active_slabs: usize::from(self.active.is_some()),
            in_flight_slabs: self.in_flight.len(),
            free_slabs: self.free.len(),
            active_cursor: self.active.as_ref().map_or(0, |s| s.cursor),
            active_leases: self.total_active_leases,
            has_unsealed: self.has_unsealed(),
            total_bytes: active_bytes + in_flight_bytes + free_bytes,
        }
    }
}

struct SlabBacking { raw: Arc<BufferRaw>, base_addr: usize }

/// True iff the ring holds the sole strong reference to `backing.raw`. Caller must hold
/// `MetalUploadRing::inner`; no `Weak` is created, and the trailing `Acquire` fence pairs with
/// the `Release` decrement in the last external `Arc::drop` (including retired `Keep`s).
fn is_backing_unique(backing: &SlabBacking) -> bool {
    if Arc::strong_count(&backing.raw) == 1 { fence(Ordering::Acquire); true } else { false }
}

/// RAII lease guard for a `Queue::write_buffer_with` staging slice during commit/drop.
pub(super) struct ViewLease<'a> { ring: &'a MetalUploadRing, slab_id: u64, offset: u64, len: u64, committed: bool }

impl ViewLease<'_> {
    #[inline] pub(super) fn slab_id(&self) -> u64 { self.slab_id }
    #[inline] pub(super) fn offset(&self) -> u64 { self.offset }
    /// Marks the slice encoded into `Shared::upload` so dropping the guard does not rewind it.
    #[inline] pub(super) fn mark_committed(&mut self) { self.committed = true; }
}

impl Drop for ViewLease<'_> {
    fn drop(&mut self) { self.ring.release_lease(self.slab_id, self.offset, self.len, self.committed); }
}

/// RAII lease guard holding an `Arc<BufferRaw>` for `write_buffer_direct` / `write_texture_direct`.
pub(super) struct UploadLease<'a> { view: ViewLease<'a>, raw: Arc<BufferRaw> }

impl UploadLease<'_> {
    #[inline] pub(super) fn slab_id(&self) -> u64 { self.view.slab_id }
    #[inline] pub(super) fn offset(&self) -> u64 { self.view.offset }
    #[inline] pub(super) fn buffer_arc(&self) -> Arc<BufferRaw> { Arc::clone(&self.raw) }
    #[inline] pub(super) fn mark_committed(&mut self) { self.view.mark_committed(); }
    /// Copies `data` into the exclusively leased, disjoint byte range of the backing slab.
    #[inline] pub(super) fn write(&mut self, data: &[u8]) {
        debug_assert_eq!(data.len() as u64, self.view.len);
        self.raw.write(self.view.offset, data);
    }
}

/// Thread-safe, fence-retired Metal staging upload ring embedded in `TrimState` on `Shared`.
pub(crate) struct MetalUploadRing {
    inner: Mutex<RingSlabPlan<SlabBacking>>,
    has_unsealed: AtomicBool,
    has_in_flight: AtomicBool,
    needs_soft_trim: AtomicBool,
    has_slabs: AtomicBool,
    active_leases: AtomicU32,
    last_retired: AtomicU64,
}

impl MetalUploadRing {
    pub(crate) const fn new() -> Self {
        Self {
            inner: Mutex::new(RingSlabPlan::new()),
            has_unsealed: AtomicBool::new(false),
            has_in_flight: AtomicBool::new(false),
            needs_soft_trim: AtomicBool::new(false),
            has_slabs: AtomicBool::new(false),
            active_leases: AtomicU32::new(0),
            last_retired: AtomicU64::new(0),
        }
    }

    #[inline] pub(super) fn needs_soft_trim(&self) -> bool { self.needs_soft_trim.load(Ordering::Acquire) }

    #[inline]
    fn sync_flags(&self, plan: &RingSlabPlan<SlabBacking>) {
        self.has_unsealed.store(plan.has_unsealed(), Ordering::Release);
        self.has_in_flight.store(plan.has_in_flight(), Ordering::Release);
        self.needs_soft_trim.store(plan.needs_soft_trim(), Ordering::Release);
        self.has_slabs.store(plan.has_any_slabs(), Ordering::Release);
        self.active_leases.store(plan.total_active_leases(), Ordering::Release);
    }

    fn lease_raw(&self, shared: &Shared, len: u64, align: u64) -> Option<(LeaseSpan, Arc<BufferRaw>)> {
        let align = normalize_align(align)?;
        if len == 0 || usize::try_from(len).is_err() || len > isize::MAX as u64 { return None; }
        let completed = self.last_retired.load(Ordering::Acquire);
        {
            let mut plan = self.inner.lock();
            if plan.has_in_flight() { plan.retire_completed(completed, is_backing_unique); }
            if let Some((span, backing)) = plan.try_lease(len, align) {
                let raw = Arc::clone(&backing.raw);
                self.sync_flags(&plan);
                return Some((span, raw));
            }
            self.sync_flags(&plan);
        }
        let slab_size = slab_capacity_for(len, shared.device.max_buffer_length() as u64)?;
        let raw = Arc::new(BufferRaw::new(shared, slab_size, Some("rune metal upload ring"))?);
        let backing = SlabBacking { base_addr: raw.raw.contents().addr(), raw };
        let completed = self.last_retired.load(Ordering::Acquire);
        let (result, unused) = {
            let mut plan = self.inner.lock();
            if plan.has_in_flight() { plan.retire_completed(completed, is_backing_unique); }
            let out = if let Some((span, existing)) = plan.try_lease(len, align) {
                (Some((span, Arc::clone(&existing.raw))), Some(backing))
            } else {
                match plan.install_and_lease(slab_size, backing, len, align) {
                    Ok((span, installed)) => (Some((span, Arc::clone(&installed.raw))), None),
                    Err(returned) => (None, Some(returned)),
                }
            };
            self.sync_flags(&plan);
            out
        };
        if let Some(unused) = unused { autoreleasepool(|| drop(unused)); }
        result
    }

    /// Leases an aligned slice for immediate overwrite (`write_buffer_direct` / `write_texture_direct`).
    pub(super) fn lease(&self, shared: &Shared, len: u64, align: u64) -> Option<UploadLease<'_>> {
        let (span, raw) = self.lease_raw(shared, len, align)?;
        Some(UploadLease { view: ViewLease { ring: self, slab_id: span.slab_id, offset: span.offset, len, committed: false }, raw })
    }

    /// Leases an aligned disjoint [`MappedRange::Live`] for `Queue::write_buffer_with`, returning
    /// `(range, zero_len)` where `zero_len` is the leading byte count overlapping previously
    /// leased storage that the caller must zero before exposing the slice (`0` on fresh bytes).
    pub(super) fn lease_range(&self, shared: &Shared, len: u64, align: u64) -> Option<(MappedRange, usize)> {
        let (span, raw) = self.lease_raw(shared, len, align)?;
        Some((raw.range(span.offset..span.offset + len), span.zero_len as usize))
    }

    /// Recovers a [`ViewLease`] guard for a `MappedRange::Live` leased from this ring, or `None`
    /// when `raw` is a standalone buffer not owned by the ring.
    #[inline]
    pub(super) fn take_view_lease(&self, raw: &Arc<BufferRaw>, ptr_addr: usize, len: usize) -> Option<ViewLease<'_>> {
        if self.active_leases.load(Ordering::Acquire) == 0 { return None; }
        let plan = self.inner.lock();
        let (slab_id, slab_size, backing) = plan.find_leased(|b| Arc::ptr_eq(&b.raw, raw))?;
        let offset = u64::try_from(ptr_addr.checked_sub(backing.base_addr)?).ok()?;
        let len_u64 = u64::try_from(len).ok()?;
        if offset.checked_add(len_u64).is_none_or(|end| end > slab_size) { return None; }
        Some(ViewLease { ring: self, slab_id, offset, len: len_u64, committed: false })
    }

    /// Marks `slab_id` referenced by an unsubmitted blit inside `Shared::upload` (caller holds
    /// `Shared::state`, serializing strictly against [`Self::seal_pending`]).
    pub(super) fn mark_encoded(&self, slab_id: u64) {
        let mut plan = self.inner.lock();
        plan.mark_encoded(slab_id);
        self.sync_flags(&plan);
    }

    fn release_lease(&self, slab_id: u64, offset: u64, len: u64, committed: bool) {
        let mut plan = self.inner.lock();
        plan.release_lease(slab_id, offset, len, committed);
        self.sync_flags(&plan);
    }

    /// Stamps `serial` onto dirty slabs and seals a dirty `active` slab on upload-buffer commit.
    #[inline]
    pub(super) fn seal_pending(&self, serial: u64) {
        if !self.has_unsealed.load(Ordering::Acquire) { return; }
        self.seal_pending_slow(serial);
    }

    #[inline(never)]
    fn seal_pending_slow(&self, serial: u64) {
        let mut plan = self.inner.lock();
        plan.seal_pending(serial);
        self.sync_flags(&plan);
    }

    /// Advances the completed fence serial and moves eligible `in_flight` slabs back to `free`.
    #[inline]
    pub(super) fn retire_completed(&self, completed_serial: u64, blocking: bool) {
        if completed_serial > self.last_retired.load(Ordering::Relaxed) {
            self.last_retired.fetch_max(completed_serial, Ordering::AcqRel);
        }
        if !self.has_in_flight.load(Ordering::Acquire) { return; }
        self.retire_completed_slow(completed_serial, blocking);
    }

    #[inline(never)]
    fn retire_completed_slow(&self, completed_serial: u64, blocking: bool) {
        let mut plan = if blocking { self.inner.lock() } else if let Some(p) = self.inner.try_lock() { p } else { return; };
        let completed = completed_serial.max(self.last_retired.load(Ordering::Acquire));
        plan.retire_completed(completed, is_backing_unique);
        self.sync_flags(&plan);
    }

    /// Releases idle slabs outside `inner` inside `autoreleasepool`. Returns `true` when a
    /// non-blocking lock was contended or (on full rest) pinned slabs remain so callers can re-arm.
    pub(super) fn trim(&self, rest: bool, blocking: bool) -> bool {
        if !self.has_slabs.load(Ordering::Acquire) || (!rest && !self.needs_soft_trim.load(Ordering::Acquire)) {
            return false;
        }
        let mut dropped = Vec::new();
        let retry = {
            let mut plan = if blocking { self.inner.lock() } else if let Some(p) = self.inner.try_lock() { p } else { return true; };
            if plan.has_in_flight() {
                plan.retire_completed(self.last_retired.load(Ordering::Acquire), is_backing_unique);
            }
            if rest { plan.clear(&mut dropped); } else { plan.soft_trim(&mut dropped); }
            self.sync_flags(&plan);
            rest && plan.has_any_slabs()
        };
        if !dropped.is_empty() { autoreleasepool(|| drop(dropped)); }
        retry
    }

    pub(super) fn stats(&self) -> RingStats { self.inner.lock().stats() }
}
