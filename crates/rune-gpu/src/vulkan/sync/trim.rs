//! Process-global idle trim and rest hooks for direct Vulkan devices (mirrors DX12 `#11301`).
//!
//! Registers each live `VulkanDeviceShared` weakly once on first queue creation and installs
//! `rune_core::rest_hooks` trim/rest callbacks via `Once`. Soft trim retains one warm 2 MiB upload
//! slab and one idle command pool; full rest drops the final warm slab, all idle command pools, and
//! empty descriptor pool chunks. Both passes enter `VulkanSync::state`, `upload_ring`, and
//! `encoder_scratch` via `try_lock` (`command_pools` and `descriptor_arena` take their leaf mutexes
//! via `lock_unpoison` and destroy removed pools outside them; retiring popped objects still uses
//! existing blocking destroy/allocator locks),
//! cap explicit reaping strictly before the earliest queued callback, and arm a packed `AtomicU64`
//! `(target_serial << 2) | mode` deferred trim consumed on the next empty explicit poll.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, Weak};

use super::super::device::VulkanDeviceShared;
use super::super::{VulkanError, lock_unpoison, try_lock_unpoison};
use super::{InFlightGuard, RetainedObject, RetainedResources, SyncBackend, VulkanSync};

pub(super) const TRIM_PENDING_NONE: u8 = 0;
pub(super) const TRIM_PENDING_SOFT: u8 = 1;
pub(super) const TRIM_PENDING_REST: u8 = 2;
const TRIM_MODE_MASK: u64 = 0b11;
const TRIM_MAX_SERIAL: u64 = u64::MAX >> 2;
const TRIM_RETAIN_SOFT: usize = 1;
const TRIM_RETAIN_REST: usize = 0;
const IDLE_QUEUE_SHRINK_CAP: usize = 8;

/// Process-global weak registry of live Vulkan logical devices (strict leaf lock).
static GLOBAL_DEVICES: WeakRegistry<VulkanDeviceShared> = WeakRegistry::new();

#[inline] fn pack_pending_trim(serial: u64, mode: u8) -> u64 { (serial.min(TRIM_MAX_SERIAL) << 2) | (u64::from(mode) & TRIM_MODE_MASK) }

/// Packed `(target_serial << 2) | mode` deferred post-poll trim state (`0` when unarmed).
pub(super) struct PendingTrim { raw: AtomicU64 }

impl PendingTrim {
    pub(super) const fn new() -> Self { Self { raw: AtomicU64::new(0) } }
    #[inline] pub(super) fn is_armed(&self) -> bool { self.raw.load(Ordering::Relaxed) != 0 }
    #[inline] pub(super) fn clear(&self) { self.raw.store(0, Ordering::Release); }

    /// Monotonically takes `max(target_serial)` and `max(mode)` so `REST` never downgrades.
    #[inline] pub(super) fn arm(&self, mode: u8, target_serial: u64) {
        debug_assert!(mode != TRIM_PENDING_NONE && u64::from(mode) <= TRIM_MODE_MASK);
        let mut cur = self.raw.load(Ordering::Relaxed);
        loop {
            let next = pack_pending_trim((cur >> 2).max(target_serial), ((cur & TRIM_MODE_MASK) as u8).max(mode));
            if next == cur { return; }
            match self.raw.compare_exchange_weak(cur, next, Ordering::Release, Ordering::Relaxed) { Ok(_) => return, Err(actual) => cur = actual }
        }
    }

    /// Consumes the armed mode once `completed >= target`, `last_submitted <= completed`, and
    /// `published >= last_submitted.max(target)`; leaves it armed on stale snapshots or lag.
    #[inline] pub(super) fn take(&self, completed: u64, last_submitted: u64, published: u64) -> u8 {
        let raw = self.raw.load(Ordering::Acquire);
        let target = raw >> 2;
        if raw == 0 || completed < target || last_submitted > completed || published < last_submitted || published < target {
            return TRIM_PENDING_NONE;
        }
        if self.raw.compare_exchange(raw, 0, Ordering::AcqRel, Ordering::Relaxed).is_ok() { (raw & TRIM_MODE_MASK) as u8 } else { TRIM_PENDING_NONE }
    }

    /// Cancels any armed trim targeting strictly `< serial`. Single `Relaxed` load when unarmed.
    #[inline] pub(super) fn cancel(&self, serial: u64) {
        let mut cur = self.raw.load(Ordering::Relaxed);
        while cur != 0 && (cur >> 2) < serial {
            match self.raw.compare_exchange_weak(cur, 0, Ordering::AcqRel, Ordering::Acquire) { Ok(_) => return, Err(actual) => cur = actual }
        }
    }
}

/// Owner-guarded weak registry that deduplicates entries and prunes dead `Weak`s on every access.
pub(super) struct WeakRegistry<T> { pub(super) entries: Mutex<Vec<Weak<T>>> }

impl<T> WeakRegistry<T> {
    pub(super) const fn new() -> Self { Self { entries: Mutex::new(Vec::new()) } }

    pub(super) fn register(&self, weak: &Weak<T>) {
        let mut list = lock_unpoison(&self.entries);
        list.retain(|entry| entry.strong_count() > 0 && !Weak::ptr_eq(entry, weak));
        if weak.strong_count() > 0 { list.push(Weak::clone(weak)); }
        if list.is_empty() { list.shrink_to_fit(); }
    }

    pub(super) fn unregister(&self, owner: &Weak<T>) {
        let mut list = lock_unpoison(&self.entries);
        list.retain(|entry| entry.strong_count() > 0 && !Weak::ptr_eq(entry, owner));
        if list.is_empty() { list.shrink_to_fit(); }
    }

    pub(super) fn snapshot_live(&self) -> Vec<Arc<T>> {
        let mut list = lock_unpoison(&self.entries);
        let mut out = Vec::with_capacity(list.len());
        list.retain(|entry| match entry.upgrade() {
            Some(item) => { out.push(item); true }
            None => false,
        });
        if list.is_empty() { list.shrink_to_fit(); }
        out
    }
}

/// Per-device deferred-trim coordination, active reap counter, and global-registry ownership slot.
pub(super) struct TrimState {
    pub(super) pending: PendingTrim,
    reap_in_flight: AtomicUsize,
    registered: AtomicBool,
    owner: OnceLock<Weak<VulkanDeviceShared>>,
}

impl TrimState {
    pub(super) const fn new() -> Self { Self { pending: PendingTrim::new(), reap_in_flight: AtomicUsize::new(0), registered: AtomicBool::new(false), owner: OnceLock::new() } }

    #[inline] pub(super) fn active_reaps(&self) -> usize { self.reap_in_flight.load(Ordering::Acquire) }
    #[inline] pub(super) fn cancel(&self, serial: u64) { self.pending.cancel(serial); }

    #[inline] pub(super) fn begin_reap(&self, active: bool) -> Option<InFlightGuard<'_>> {
        if !active { return None; }
        self.reap_in_flight.fetch_add(1, Ordering::Release);
        Some(InFlightGuard(&self.reap_in_flight, 1))
    }

    pub(super) fn unregister(&self) {
        self.pending.clear();
        if let Some(owner) = self.owner.get() { GLOBAL_DEVICES.unregister(owner); }
        self.registered.store(false, Ordering::Release);
    }
}

/// Runs `trim_idle` for each live device after releasing `GLOBAL_DEVICES`.
///
/// Teardown boundary: if the last external `Arc<VulkanDeviceShared>` drops mid-hook after
/// `snapshot_live` upgrades it, dropping `shared` here runs `VulkanDeviceShared::drop` ->
/// `VulkanSync::shutdown` off-lock on the hook thread (so `unregister()` cannot deadlock). The
/// callback-free cap in `trim_idle` governs only the explicit reap pass; concurrent final-`Arc`
/// teardown delegates to `VulkanDeviceShared::drop` (matching DX12 `#11301`).
fn run_all_devices(rest: bool) { for shared in GLOBAL_DEVICES.snapshot_live() { shared.sync.trim_idle(&shared, rest); } }

fn trim_all_devices() { run_all_devices(false); }
fn rest_all_devices() { run_all_devices(true); }

/// Ensures `shared` is weakly registered for process-global trim and rest hooks.
/// Single `Acquire` load once registered so per-present `VulkanQueue::new` takes zero locks.
#[inline] pub(super) fn register_device(shared: &Arc<VulkanDeviceShared>) { if !shared.sync.trim.registered.load(Ordering::Acquire) { register_device_slow(shared); } }

#[cold] #[inline(never)] fn register_device_slow(shared: &Arc<VulkanDeviceShared>) {
    static HOOKS_REGISTERED: Once = Once::new();
    let weak = Arc::downgrade(shared);
    shared.sync.trim.owner.get_or_init(|| Weak::clone(&weak));
    GLOBAL_DEVICES.register(&weak);
    HOOKS_REGISTERED.call_once(|| {
        rune_core::rest_hooks::register_global_trim_hook(trim_all_devices);
        rune_core::rest_hooks::register_global_rest_hook(rest_all_devices);
    });
    shared.sync.trim.registered.store(true, Ordering::Release);
}

fn trim_idle_pools(shared: &VulkanDeviceShared, rest: bool) -> bool {
    let retain = if rest { TRIM_RETAIN_REST } else { TRIM_RETAIN_SOFT };
    let ring = shared.upload_ring.trim_to(&shared.raw, &shared.allocator, retain);
    let scratch_ok = shared.encoder_scratch.try_clear();
    shared.command_pools.trim_to(&shared.raw, retain);
    shared.descriptor_arena.trim_idle(&shared.raw, rest);
    shared.allocator.trim_empty_slabs(&shared.raw, retain);
    ring.contended || ring.has_pinned || !scratch_ok
}

impl RetainedResources {
    /// Highest serial eligible for callback-free reaping (`Some(u64::MAX)` without callbacks,
    /// `None` if a callback sits at serial `0`).
    pub(super) fn trim_reap_cap(&self) -> Option<u64> {
        self.entries.iter()
            .find(|(_, batch)| batch.iter().any(|obj| matches!(obj, RetainedObject::Callback(_))))
            .map_or(Some(u64::MAX), |&(serial, _)| serial.checked_sub(1))
    }
}

impl VulkanSync {
    #[cold] #[inline(never)] pub(super) fn trim_idle(&self, shared: &VulkanDeviceShared, rest: bool) {
        let mut had_reap = self.trim.active_reaps() != 0;
        let device_lost = shared.is_hardware_lost()
            || matches!(self.poll_completed_inner(shared, u64::MAX, false), Err(VulkanError::DeviceLost));
        had_reap |= self.trim.active_reaps() != 0;
        trim_idle_pools(shared, rest);
        if device_lost || shared.is_hardware_lost() { return; }
        let mode = if rest { TRIM_PENDING_REST } else { TRIM_PENDING_SOFT };
        self.trim.pending.arm(mode, self.last_submitted.load(Ordering::Acquire));
        if had_reap && self.trim.active_reaps() == 0 { trim_idle_pools(shared, rest); }
    }

    #[inline] pub(super) fn finish_pending_trim(&self, shared: &VulkanDeviceShared) { if self.trim.pending.is_armed() { self.finish_pending_trim_slow(shared); } }

    #[cold] #[inline(never)] fn finish_pending_trim_slow(&self, shared: &VulkanDeviceShared) {
        if shared.is_hardware_lost() { self.trim.pending.clear(); return; }
        let (mode, published) = {
            let Some(_submit_guard) = try_lock_unpoison(&shared.submit_lock) else { return; };
            let Some(mut state) = try_lock_unpoison(&self.state) else { return; };
            if self.trim.active_reaps() != 0 || shared.pending_writes.has_pending() || state.retained.pending_batches() != 0 { return; }
            if let SyncBackend::FenceRing { in_flight, .. } = &state.backend && !in_flight.is_empty() { return; }
            let published = self.last_submitted.load(Ordering::Acquire);
            let mode = self.trim.pending.take(self.last_completed.load(Ordering::Acquire), published, published);
            if mode != TRIM_PENDING_NONE {
                if state.retained.entries.capacity() > IDLE_QUEUE_SHRINK_CAP { state.retained.entries.shrink_to_fit(); }
                if let SyncBackend::FenceRing { in_flight, .. } = &mut state.backend && in_flight.capacity() > IDLE_QUEUE_SHRINK_CAP { in_flight.shrink_to_fit(); }
            }
            (mode, published)
        };
        if mode != TRIM_PENDING_NONE && trim_idle_pools(shared, mode >= TRIM_PENDING_REST) && !shared.is_hardware_lost() {
            self.rearm_if_unchanged(mode, published);
        }
    }

    /// Re-arms `(mode, published)` under `self.state` so a concurrent `commit_submit` cannot
    /// publish and cancel between the serial check and `arm` (no extra `SeqCst` fence on submit).
    pub(super) fn rearm_if_unchanged(&self, mode: u8, published: u64) -> bool {
        let _state = lock_unpoison(&self.state);
        if self.last_submitted.load(Ordering::Acquire) != published { return false; }
        self.trim.pending.arm(mode, published); true
    }
}
