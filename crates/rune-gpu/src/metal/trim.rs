//! Process-global idle trim and rest hooks for native Apple Metal devices (mirrors DX12 `#11301`
//! and Vulkan `#11326`).
//!
//! Registers each live `Shared` weakly once on device creation and installs `rune_core::rest_hooks`
//! trim/rest callbacks via `Once`. Soft trim reaps completed command buffers without running user
//! callbacks, drops idle buffer spares past `SPARE_IDLE_COOLDOWN`, trims `SubmitPool`, and clears
//! spare submit-slot cells while keeping `State::spare` vectors and `MTLLibrary` caches warm. Full
//! rest additionally force-drops idle spares immediately, releases pooled `State::spare` vectors,
//! and drops cached precompiled `MTLLibrary` handles (`Loaded -> Cold`). Objective-C releases run
//! outside mutexes inside `rune_objc::autoreleasepool`. `TrimState::scan_lock` + `scan_flags`
//! serialize `trim_spares` (avoiding races across `store.rs`'s `mem::take`) using `SeqCst` Dekker
//! fences so a concurrent soft scan never defeats an escalated full rest. A packed `AtomicU64`
//! `(target_serial << 2) | mode` deferred trim is consumed on the next genuinely empty `Shared::poll`
//! or handed off by the last finishing reaper (`ReapGuard::finish`).

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Arc, Once, OnceLock, Weak};

use rune_core::sync::Mutex;
use rune_objc::autoreleasepool;

use super::Shared;
use super::upload_ring::MetalUploadRing;

pub(super) const TRIM_PENDING_NONE: u8 = 0;
pub(super) const TRIM_PENDING_SOFT: u8 = 1;
pub(super) const TRIM_PENDING_REST: u8 = 2;
const TRIM_MODE_MASK: u64 = 0b11;
const TRIM_MAX_SERIAL: u64 = u64::MAX >> 2;
const SCAN_MODE_MASK: u8 = 0b11;
const SCAN_DEFERRED: u8 = 0b100;
pub(super) const IDLE_QUEUE_SHRINK_CAP: usize = 8;

/// Process-global weak registry of live native Metal logical devices (strict leaf lock).
static GLOBAL_DEVICES: WeakRegistry<Shared> = WeakRegistry::new();

#[inline] fn pack_pending_trim(serial: u64, mode: u8) -> u64 { (serial.min(TRIM_MAX_SERIAL) << 2) | (u64::from(mode) & TRIM_MODE_MASK) }

/// Packed `(target_serial << 2) | mode` deferred post-poll trim state (`0` when unarmed).
pub(super) struct PendingTrim { raw: AtomicU64 }

impl PendingTrim {
    pub(super) const fn new() -> Self { Self { raw: AtomicU64::new(0) } }
    #[inline] pub(super) fn is_armed(&self) -> bool { self.raw.load(Ordering::Relaxed) != 0 }
    #[inline] pub(super) fn is_armed_seq_cst(&self) -> bool { self.raw.load(Ordering::SeqCst) != 0 }
    #[inline] pub(super) fn clear(&self) { self.raw.store(0, Ordering::Release); }

    /// Monotonically takes `max(target_serial)` and `max(mode)` so `REST` never downgrades.
    #[inline] pub(super) fn arm(&self, mode: u8, target_serial: u64) {
        debug_assert!(mode != TRIM_PENDING_NONE && u64::from(mode) <= TRIM_MODE_MASK);
        let mut cur = self.raw.load(Ordering::SeqCst);
        loop {
            let next = pack_pending_trim((cur >> 2).max(target_serial), ((cur & TRIM_MODE_MASK) as u8).max(mode));
            if next == cur { return; }
            match self.raw.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst) { Ok(_) => return, Err(actual) => cur = actual }
        }
    }

    /// Consumes the armed mode once `completed >= target` and `last_submitted <= completed`;
    /// leaves it armed on stale snapshots or remaining submitted work.
    #[inline] pub(super) fn take(&self, completed: u64, last_submitted: u64) -> u8 {
        let mut raw = self.raw.load(Ordering::SeqCst);
        loop {
            if raw == 0 || completed < (raw >> 2) || last_submitted > completed { return TRIM_PENDING_NONE; }
            match self.raw.compare_exchange_weak(raw, 0, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return (raw & TRIM_MODE_MASK) as u8,
                Err(actual) => raw = actual,
            }
        }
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
        let mut list = self.entries.lock();
        list.retain(|entry| entry.strong_count() > 0 && !Weak::ptr_eq(entry, weak));
        if weak.strong_count() > 0 { list.push(Weak::clone(weak)); }
        if list.is_empty() { list.shrink_to_fit(); }
    }

    pub(super) fn unregister(&self, owner: &Weak<T>) {
        let mut list = self.entries.lock();
        list.retain(|entry| entry.strong_count() > 0 && !Weak::ptr_eq(entry, owner));
        if list.is_empty() { list.shrink_to_fit(); }
    }

    pub(super) fn snapshot_live(&self) -> Vec<Arc<T>> {
        let mut list = self.entries.lock();
        let mut out = Vec::with_capacity(list.len());
        list.retain(|entry| match entry.upgrade() { Some(item) => { out.push(item); true } None => false });
        if list.is_empty() { list.shrink_to_fit(); }
        out
    }
}

/// RAII guard keeping `TrimState::reap_in_flight` elevated while a caller drops popped `Keep`s.
pub(super) struct ReapGuard<'a> {
    counter: &'a AtomicUsize,
    active: bool,
}

impl ReapGuard<'_> {
    /// Releases the guard with `SeqCst` ordering and returns `true` if this was the last active
    /// reaper (`1 -> 0`), disarming `Drop` so the counter is never decremented twice.
    #[inline] pub(super) fn finish(mut self) -> bool {
        self.active = false;
        self.counter.fetch_sub(1, Ordering::SeqCst) == 1
    }
}

impl Drop for ReapGuard<'_> {
    fn drop(&mut self) { if self.active { self.counter.fetch_sub(1, Ordering::SeqCst); } }
}

/// Per-device deferred-trim coordination, scan serialization, active reap counter, and registry slot.
pub(super) struct TrimState {
    pub(super) pending: PendingTrim,
    pub(super) scan_lock: Mutex<()>,
    scan_flags: AtomicU8,
    last_submitted: AtomicU64,
    reap_in_flight: AtomicUsize,
    registered: AtomicBool,
    owner: OnceLock<Weak<Shared>>,
    pub(super) upload_ring: MetalUploadRing,
}

impl TrimState {
    pub(super) const fn new() -> Self {
        Self { pending: PendingTrim::new(), scan_lock: Mutex::new(()), scan_flags: AtomicU8::new(0), last_submitted: AtomicU64::new(0), reap_in_flight: AtomicUsize::new(0), registered: AtomicBool::new(false), owner: OnceLock::new(), upload_ring: MetalUploadRing::new() }
    }

    #[inline] pub(super) fn last_submitted(&self) -> u64 { self.last_submitted.load(Ordering::Acquire) }
    #[inline] pub(super) fn active_reaps(&self) -> usize { self.reap_in_flight.load(Ordering::SeqCst) }
    #[inline] pub(super) fn has_pending_scan(&self) -> bool { self.scan_flags.load(Ordering::SeqCst) != 0 }

    #[inline] pub(super) fn begin_reap(&self) -> ReapGuard<'_> {
        self.reap_in_flight.fetch_add(1, Ordering::SeqCst);
        ReapGuard { counter: &self.reap_in_flight, active: true }
    }

    /// Publishes `serial` and cancels strictly older armed trims (`< serial`). Callers must hold
    /// `Shared::state` so `rearm_if_unchanged` cannot race ahead without a `SeqCst` fence.
    #[inline] pub(super) fn record_submit(&self, serial: u64) {
        debug_assert!(self.last_submitted.load(Ordering::Relaxed) <= serial);
        self.last_submitted.store(serial, Ordering::Release);
        self.pending.cancel(serial);
    }

    /// Seals dirty upload-ring slabs with `serial`, the shared-event value assigned to the
    /// committed `State::uploads` command buffer. Callers must hold `Shared::state`.
    #[inline] pub(super) fn seal_upload_submit(&self, serial: u64) {
        self.upload_ring.seal_pending(serial);
    }

    /// Re-arms `(mode, expected_serial)` under `lock` only while `current_serial(&state)` equals
    /// `expected_serial`, serializing against concurrent submits without a `SeqCst` fence.
    pub(super) fn rearm_if_unchanged<S>(&self, lock: &Mutex<S>, current_serial: impl FnOnce(&S) -> u64, mode: u8, expected_serial: u64) -> bool {
        let state = lock.lock();
        if current_serial(&state) != expected_serial { return false; }
        self.pending.arm(mode, expected_serial);
        true
    }

    /// Records an immediate scan mode (`NONE`/`SOFT`/`REST`) and/or a deferred-drain request with
    /// `SeqCst` ordering so `drain_scans` cannot miss it across `scan_lock` release.
    pub(super) fn request_scan(&self, mode: u8, deferred: bool) {
        let defer_bit = if deferred { SCAN_DEFERRED } else { 0 };
        let mut cur = self.scan_flags.load(Ordering::SeqCst);
        loop {
            let next = (cur & SCAN_MODE_MASK).max(mode & SCAN_MODE_MASK) | (cur & SCAN_DEFERRED) | defer_bit;
            if next == cur { return; }
            match self.scan_flags.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst) { Ok(_) => return, Err(actual) => cur = actual }
        }
    }

    /// Drains pending immediate and deferred scans under `scan_lock` (`try_lock`), pairing `SeqCst`
    /// fences before `try_lock` and after `drop(scan)` so no concurrent `request_scan` is lost.
    pub(super) fn drain_scans(&self, mut run_immediate: impl FnMut(u8), mut run_deferred: impl FnMut()) {
        loop {
            fence(Ordering::SeqCst);
            let Some(scan) = self.scan_lock.try_lock() else { return; };
            loop {
                let flags = self.scan_flags.swap(0, Ordering::SeqCst);
                if flags == 0 { break; }
                let imm = flags & SCAN_MODE_MASK;
                if imm != TRIM_PENDING_NONE { run_immediate(imm); }
                if (flags & SCAN_DEFERRED) != 0 { run_deferred(); }
            }
            drop(scan);
            fence(Ordering::SeqCst);
            if !self.has_pending_scan() { return; }
        }
    }

    pub(super) fn unregister(&self) {
        self.pending.clear();
        self.scan_flags.store(0, Ordering::Release);
        if let Some(owner) = self.owner.get() { GLOBAL_DEVICES.unregister(owner); }
        self.registered.store(false, Ordering::Release);
    }
}

/// Runs `trim_idle` for each live device after releasing `GLOBAL_DEVICES` inside an autoreleasepool.
///
/// Teardown boundary: if the last external `Arc<Shared>` drops mid-hook after `snapshot_live`
/// upgrades it, dropping `shared` here runs `Shared::drop` off-lock on the hook thread (so
/// `unregister()` cannot deadlock `GLOBAL_DEVICES` or `rest_hooks`). The callback-free invariant in
/// `trim_idle` governs only the explicit `try_reap` pass; concurrent final-`Arc` teardown delegates
/// to `Shared::drop` (draining in-flight work and queued callbacks, matching `#11301` / `#11326`).
fn run_all_devices(rest: bool) {
    let devices = GLOBAL_DEVICES.snapshot_live();
    if !devices.is_empty() { autoreleasepool(|| { for shared in devices { shared.trim_idle(rest); } }); }
}

fn trim_all_devices() { run_all_devices(false); }
fn rest_all_devices() { run_all_devices(true); }

/// Ensures `shared` is weakly registered for process-global trim and rest hooks.
/// Single `Acquire` load once registered so repeated calls take zero locks.
#[inline] pub(super) fn register_device(shared: &Arc<Shared>) { if !shared.trim.registered.load(Ordering::Acquire) { register_device_slow(shared); } }

#[cold] #[inline(never)] fn register_device_slow(shared: &Arc<Shared>) {
    static HOOKS_REGISTERED: Once = Once::new();
    let weak = Arc::downgrade(shared);
    shared.trim.owner.get_or_init(|| Weak::clone(&weak));
    GLOBAL_DEVICES.register(&weak);
    HOOKS_REGISTERED.call_once(|| {
        rune_core::rest_hooks::register_global_trim_hook(trim_all_devices);
        rune_core::rest_hooks::register_global_rest_hook(rest_all_devices);
    });
    shared.trim.registered.store(true, Ordering::Release);
}

fn try_drop_builtin(shared: &Shared) -> bool {
    let Some(dropped) = shared.builtin.try_lock().map(|mut state| state.release_all()) else { return false; };
    if !dropped.is_empty() { autoreleasepool(|| drop(dropped)); }
    true
}

/// Caller must hold `shared.trim.scan_lock`.
fn trim_idle_pools(shared: &Shared, rest: bool) -> bool {
    shared.trim_spares(rest);
    let ring_retry = shared.trim.upload_ring.trim(rest, false);
    let pool_ok = shared.try_trim_submit_pool(rest);
    let builtin_ok = !rest || try_drop_builtin(shared);
    ring_retry || !pool_ok || !builtin_ok || (rest && shared.has_spares.load(Ordering::Acquire))
}

impl Shared {
    fn try_trim_submit_pool(&self, drop_spares: bool) -> bool {
        self.pool.trim();
        let Some(mut st) = self.state.try_lock() else { return false; };
        let dropped = if drop_spares { std::mem::take(&mut st.spare) } else { for keep in &mut st.spare { keep.clear_spare_slot(); } Vec::new() };
        drop(st);
        if !dropped.is_empty() { autoreleasepool(|| drop(dropped)); }
        true
    }

    fn run_deferred_trim(&self) {
        if self.is_lost() { self.trim.pending.clear(); return; }
        let Some((mode, published, dropped_keeps)) = self.take_idle_pending_trim() else { return; };
        if !dropped_keeps.is_empty() { autoreleasepool(|| drop(dropped_keeps)); }
        if trim_idle_pools(self, mode >= TRIM_PENDING_REST) && !self.is_lost() {
            self.trim.rearm_if_unchanged(&self.state, |st| st.last, mode, published);
        }
    }

    fn drain_scans(&self) {
        self.trim.drain_scans(
            |mode| { trim_idle_pools(self, mode >= TRIM_PENDING_REST); },
            || self.run_deferred_trim(),
        );
    }

    /// Serializes `Shared::trim_spares(force_idle)` and upload-ring trimming under `scan_lock`
    /// (strictly outermost device lock). Returns `true` when the upload ring contended or (on
    /// `force_idle`) still holds pinned slabs, re-arming deferred `TRIM_PENDING_REST` so the next
    /// idle poll releases them once unpinned.
    #[inline] pub(super) fn trim_spares_guarded(&self, force_idle: bool, blocking: bool) -> bool {
        if !force_idle && !self.has_spares.load(Ordering::Acquire) && !self.trim.upload_ring.needs_soft_trim() { return false; }
        self.trim_spares_guarded_slow(force_idle, blocking)
    }

    #[cold] #[inline(never)] fn trim_spares_guarded_slow(&self, force_idle: bool, blocking: bool) -> bool {
        let scan = if blocking {
            self.trim.scan_lock.lock()
        } else if let Some(scan) = self.trim.scan_lock.try_lock() {
            scan
        } else {
            return force_idle || self.trim.upload_ring.needs_soft_trim();
        };
        let published = self.trim.last_submitted();
        self.trim_spares(force_idle);
        let retry = self.trim.upload_ring.trim(force_idle, blocking);
        drop(scan);
        if force_idle && retry && !self.is_lost() {
            self.trim.rearm_if_unchanged(&self.state, |st| st.last, TRIM_PENDING_REST, published);
        }
        fence(Ordering::SeqCst);
        if self.trim.has_pending_scan() { self.drain_scans(); }
        retry
    }

    /// Releases `guard` once popped `Keep`s have dropped and hands off any armed deferred trim when
    /// this was the last active reaper (`1 -> 0`), wrapping the drain in `autoreleasepool`.
    #[inline] pub(super) fn finish_reap(&self, guard: ReapGuard<'_>) {
        if guard.finish() && self.trim.pending.is_armed_seq_cst() {
            autoreleasepool(|| self.finish_pending_trim_slow());
        }
    }

    #[cold] #[inline(never)] pub(super) fn trim_idle(&self, rest: bool) {
        let snapshot = self.try_reap();
        let mode = if rest { TRIM_PENDING_REST } else { TRIM_PENDING_SOFT };
        if self.is_lost() {
            self.trim.pending.clear();
        } else {
            let target = snapshot.map_or_else(|| self.trim.last_submitted(), |last| last.max(self.trim.last_submitted()));
            self.trim.pending.arm(mode, target);
        }
        self.trim.request_scan(mode, false);
        self.drain_scans();
    }

    #[inline] pub(super) fn finish_pending_trim(&self) { if self.trim.pending.is_armed() { self.finish_pending_trim_slow(); } }

    #[cold] #[inline(never)] fn finish_pending_trim_slow(&self) {
        if self.is_lost() { self.trim.pending.clear(); return; }
        self.trim.request_scan(TRIM_PENDING_NONE, true);
        self.drain_scans();
    }
}
