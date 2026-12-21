//! Bounded, fence-gated pool of direct-queue `ID3D12CommandAllocator` and closed
//! `ID3D12GraphicsCommandList` handles shared across user encoders, staged uploads, lazy-init
//! preambles, and submit-time state-transition preambles.
//!
//! Safety invariant: callers may return an allocator or command list only after either (a) the GPU
//! fence for the submission referencing it has completed (`serial <= completed`), or (b) the
//! submission never executed and any open command list referencing the allocator was closed (or
//! dropped) before the allocator is reset.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, Weak};

use crate::win_com::d3d12::*;
use crate::win_com::{HResult, SendCom};

use crate::dx12::Dx12Error;
use crate::dx12::command::{
    AllocatorTrimEffect, AllocatorTrimEvent, AllocatorTrimState, Dx12EncoderScratch,
    SubmissionStats,
};
use crate::dx12::upload::Dx12MemoryAllocator;

/// Maximum idle `ID3D12CommandAllocator` instances retained per device (covers user encoders plus
/// upload, lazy-init, and state preambles across up to ~3–4 frames in flight).
pub(crate) const ALLOCATOR_POOL_CAP: usize = 16;
/// Maximum idle closed `ID3D12GraphicsCommandList` instances retained per device.
pub(crate) const LIST_POOL_CAP: usize = 16;

/// Process-global weak handles to live DX12 sync states so `rune_core::rest_hooks`
/// (`trim_unused`, `give_back`, and OS `memory_warning` passes) drain idle pools from any thread—
/// including after Windows GPU handover creates a device on a temporary worker thread that exits.
static GLOBAL_SYNC_POOLS: OnceLock<Mutex<Vec<Weak<super::Dx12SyncState>>>> = OnceLock::new();

fn run_all_pools(rest: bool) {
    let Some(mutex) = GLOBAL_SYNC_POOLS.get() else {
        return;
    };
    let live: Vec<Arc<super::Dx12SyncState>> = {
        let mut list = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(list.len());
        list.retain(|weak| match weak.upgrade() {
            Some(sync) => {
                out.push(sync);
                true
            }
            None => false,
        });
        if list.is_empty() {
            list.shrink_to_fit();
        }
        out
    };
    for sync in live {
        sync.trim_idle(rest);
    }
}

pub(crate) fn trim_all_pools() {
    run_all_pools(false);
}

fn rest_all_pools() {
    run_all_pools(true);
}

/// Registers `sync` (weakly) in the process-global registry and installs global
/// `rune_core::rest_hooks` trim and rest callbacks so idle pooled handles, upload slabs, and
/// empty placed heaps are evicted when `trim_unused`, `give_back`, or `memory_warning` fires on
/// any thread (including after GPU handover from a worker thread). Dead `Weak` entries are pruned
/// on register and trim.
pub(crate) fn register_global_hooks(
    sync: &Arc<super::Dx12SyncState>,
    allocator: &Arc<Dx12MemoryAllocator>,
) {
    static HOOKS_REGISTERED: Once = Once::new();
    sync.cmd_pool.set_allocator(allocator);
    {
        let mut list = GLOBAL_SYNC_POOLS
            .get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        list.retain(|weak| {
            weak.strong_count() > 0 && !std::ptr::eq(weak.as_ptr(), Arc::as_ptr(sync))
        });
        list.push(Arc::downgrade(sync));
    }
    HOOKS_REGISTERED.call_once(|| {
        rune_core::rest_hooks::register_global_trim_hook(trim_all_pools);
        rune_core::rest_hooks::register_global_rest_hook(rest_all_pools);
    });
}

#[cfg(test)]
pub(crate) fn is_pool_registered(target: &Weak<super::Dx12SyncState>) -> bool {
    GLOBAL_SYNC_POOLS.get().is_some_and(|m| {
        m.lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|weak| std::ptr::eq(weak.as_ptr(), target.as_ptr()))
    })
}

/// Simple LIFO bounded pool returning overflow and trimmed items so callers drop COM refs strictly
/// outside the mutex.
pub(crate) struct BoundedPool<T> {
    cap: usize,
    items: Vec<T>,
}

impl<T> BoundedPool<T> {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cap,
            items: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn pop(&mut self) -> Option<T> {
        self.items.pop()
    }

    #[inline]
    pub(crate) fn push(&mut self, item: T) -> Option<T> {
        if self.items.len() < self.cap {
            self.items.push(item);
            None
        } else {
            Some(item)
        }
    }

    /// Drains all idle entries and releases the backing storage so callers drop COM refs outside
    /// the mutex while leaving `cap` intact for subsequent reuse.
    #[inline]
    pub(crate) fn trim(&mut self) -> Vec<T> {
        std::mem::take(&mut self.items)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }
}

const POOL_ALLOCATORS_NON_EMPTY: u8 = 1 << 0;
const POOL_LISTS_NON_EMPTY: u8 = 1 << 1;
const POOL_SCRATCHES_NON_EMPTY: u8 = 1 << 2;
const POOL_ALL_NON_EMPTY: u8 =
    POOL_ALLOCATORS_NON_EMPTY | POOL_LISTS_NON_EMPTY | POOL_SCRATCHES_NON_EMPTY;
pub(super) const TRIM_PENDING_NONE: u8 = 0;
pub(super) const TRIM_PENDING_SOFT: u8 = 1;
pub(super) const TRIM_PENDING_REST: u8 = 2;
const TRIM_MODE_MASK: u64 = 0b11;
const TRIM_MAX_SERIAL: u64 = u64::MAX >> 2;

#[inline]
fn pack_pending_trim(serial: u64, mode: u8) -> u64 {
    (serial.min(TRIM_MAX_SERIAL) << 2) | (u64::from(mode) & TRIM_MODE_MASK)
}

/// Shared pool of idle direct-queue command allocators, closed command lists, and cleared
/// encoder scratch allocations.
pub(crate) struct CommandPool {
    vendor_id: u32,
    removed: Arc<AtomicBool>,
    allocators: Mutex<BoundedPool<(SendCom<ID3D12CommandAllocator>, AllocatorTrimState)>>,
    lists: Mutex<BoundedPool<SendCom<ID3D12GraphicsCommandList>>>,
    scratches: Mutex<BoundedPool<Box<Dx12EncoderScratch>>>,
    /// Bitmask mirroring non-emptiness of `allocators`, `lists`, and `scratches`; each bit is
    /// updated strictly while holding that pool's mutex (`Release`) and read via `Acquire` in
    /// [`Self::needs_reap`].
    non_empty_mask: AtomicU8,
    allocator: OnceLock<Weak<Dx12MemoryAllocator>>,
    /// Packed `(target_serial << 2) | mode` (`0` when unarmed; `mode` in `TRIM_PENDING_*`).
    pending_trim: AtomicU64,
    #[cfg(test)]
    allocators_created: AtomicU64,
    #[cfg(test)]
    lists_created: AtomicU64,
    #[cfg(test)]
    lists_reset: AtomicU64,
}

impl CommandPool {
    pub(crate) fn new(vendor_id: u32, removed: Arc<AtomicBool>) -> Self {
        Self {
            vendor_id,
            removed,
            allocators: Mutex::new(BoundedPool::new(ALLOCATOR_POOL_CAP)),
            lists: Mutex::new(BoundedPool::new(LIST_POOL_CAP)),
            scratches: Mutex::new(BoundedPool::new(ALLOCATOR_POOL_CAP)),
            non_empty_mask: AtomicU8::new(0),
            allocator: OnceLock::new(),
            pending_trim: AtomicU64::new(0),
            #[cfg(test)]
            allocators_created: AtomicU64::new(0),
            #[cfg(test)]
            lists_created: AtomicU64::new(0),
            #[cfg(test)]
            lists_reset: AtomicU64::new(0),
        }
    }

    #[inline]
    fn pop_pool<T>(&self, mutex: &Mutex<BoundedPool<T>>, bit: u8) -> Option<T> {
        let mut pool = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let item = pool.pop()?;
        if pool.is_empty() {
            self.non_empty_mask.fetch_and(!bit, Ordering::Release);
        }
        Some(item)
    }

    #[inline]
    fn push_pool<T>(&self, mutex: &Mutex<BoundedPool<T>>, bit: u8, item: T) -> Option<T> {
        let mut pool = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let was_empty = pool.is_empty();
        let overflow = pool.push(item);
        if was_empty && overflow.is_none() {
            self.non_empty_mask.fetch_or(bit, Ordering::Release);
        }
        overflow
    }

    #[inline]
    fn trim_pool<T>(&self, mutex: &Mutex<BoundedPool<T>>, bit: u8) -> Vec<T> {
        let mut pool = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let drained = pool.trim();
        if !drained.is_empty() {
            self.non_empty_mask.fetch_and(!bit, Ordering::Release);
        }
        drained
    }

    #[inline]
    fn is_removed(&self) -> bool {
        self.removed.load(Ordering::Acquire)
    }

    #[cold]
    fn mark_removed_and_trim(&self) {
        self.removed.store(true, Ordering::Release);
        self.trim();
    }

    #[cold]
    pub(crate) fn note_win_error(&self, context: &'static str, err: &HResult) -> Dx12Error {
        let mapped = Dx12Error::from_win(context, err);
        if mapped.is_device_lost() {
            self.mark_removed_and_trim();
        }
        mapped
    }

    /// Drops all idle pooled command allocators, closed command lists, and encoder scratch
    /// allocations (and their backing
    /// buffers) strictly outside the pool mutexes. Never touches in-flight entries (which remain
    /// pinned in `Dx12SyncState::in_flight` until their GPU fence completes).
    pub(crate) fn trim(&self) {
        let lists = self.trim_pool(&self.lists, POOL_LISTS_NON_EMPTY);
        let allocs = self.trim_pool(&self.allocators, POOL_ALLOCATORS_NON_EMPTY);
        let scratches = self.trim_pool(&self.scratches, POOL_SCRATCHES_NON_EMPTY);
        drop(lists);
        drop(allocs);
        drop(scratches);
    }

    pub(super) fn set_allocator(&self, allocator: &Arc<Dx12MemoryAllocator>) {
        drop(self.allocator.set(Arc::downgrade(allocator)));
    }

    pub(super) fn trim_allocator(&self) {
        if let Some(allocator) = self.allocator.get().and_then(Weak::upgrade) {
            allocator.trim();
        }
    }

    #[inline]
    pub(super) fn has_pending_trim(&self) -> bool {
        self.pending_trim.load(Ordering::Relaxed) != 0
    }

    /// Arms a deferred post-poll trim, monotonically taking the max of both `target_serial` and
    /// `mode` so an armed `TRIM_PENDING_REST` is never downgraded to `TRIM_PENDING_SOFT`.
    #[inline]
    pub(super) fn arm_pending_trim(&self, mode: u8, target_serial: u64) {
        debug_assert!(mode != TRIM_PENDING_NONE && u64::from(mode) <= TRIM_MODE_MASK);
        let mut cur = self.pending_trim.load(Ordering::Relaxed);
        loop {
            let next = pack_pending_trim(
                (cur >> 2).max(target_serial),
                ((cur & TRIM_MODE_MASK) as u8).max(mode),
            );
            if next == cur {
                return;
            }
            match self.pending_trim.compare_exchange_weak(
                cur,
                next,
                Ordering::Release,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Consumes the armed trim mode only when `completed` reaches the armed target serial, no
    /// newer submission is outstanding (`last_submitted <= completed`), and every submitted serial
    /// is published (`published >= last_submitted` and `published >= target_serial`), leaving it
    /// armed on stale snapshots, unpublished submissions, or concurrent upgrades.
    #[inline]
    pub(super) fn take_pending_trim(
        &self,
        completed: u64,
        last_submitted: u64,
        published: u64,
    ) -> u8 {
        let raw = self.pending_trim.load(Ordering::Acquire);
        let target = raw >> 2;
        if raw == 0
            || completed < target
            || last_submitted > completed
            || published < last_submitted
            || published < target
        {
            return TRIM_PENDING_NONE;
        }
        if self
            .pending_trim
            .compare_exchange(raw, 0, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            (raw & TRIM_MODE_MASK) as u8
        } else {
            TRIM_PENDING_NONE
        }
    }

    /// Cancels any armed trim targeting a serial strictly older than `serial`, keeping trims armed
    /// concurrently after `serial` was allocated. Single `Relaxed` load when unarmed.
    #[inline]
    pub(super) fn cancel_pending_trim(&self, serial: u64) {
        let mut cur = self.pending_trim.load(Ordering::Relaxed);
        while cur != 0 && (cur >> 2) < serial {
            match self.pending_trim.compare_exchange_weak(
                cur,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Returns a pooled, cleared encoder scratch allocation or allocates a fresh one on miss.
    pub(crate) fn acquire_scratch(&self) -> Box<Dx12EncoderScratch> {
        if self.is_removed() {
            self.trim();
            return Box::default();
        }
        self.pop_pool(&self.scratches, POOL_SCRATCHES_NON_EMPTY).unwrap_or_default()
    }

    /// Clears every retained GPU/COM and tracking reference from `scratch` strictly outside the
    /// pool mutex and returns the cleared allocation to the bounded idle pool.
    pub(crate) fn release_scratch(&self, mut scratch: Box<Dx12EncoderScratch>) {
        scratch.clear();
        if self.is_removed() {
            drop(scratch);
            self.trim();
            return;
        }
        let overflow = self.push_pool(&self.scratches, POOL_SCRATCHES_NON_EMPTY, scratch);
        drop(overflow);
        if self.is_removed() {
            self.trim();
        }
    }

    /// Returns `true` when any idle pool is empty, so callers can opportunistically reap
    /// completed submissions without locking pool mutexes or querying the fence on warm hits.
    #[inline]
    pub(crate) fn needs_reap(&self) -> bool {
        self.non_empty_mask.load(Ordering::Acquire) != POOL_ALL_NON_EMPTY
    }

    pub(crate) fn acquire_allocator(
        &self,
        device: &ID3D12Device,
        vendor_id: u32,
        context: &'static str,
    ) -> Result<(SendCom<ID3D12CommandAllocator>, AllocatorTrimState), Dx12Error> {
        if self.is_removed() {
            self.trim();
            return Err(Dx12Error::DeviceLost(
                "command allocator requested after device loss".into(),
            ));
        }
        if let Some(entry) = self.pop_pool(&self.allocators, POOL_ALLOCATORS_NON_EMPTY) {
            return Ok(entry);
        }
        // SAFETY: create a fresh direct command allocator on the live `ID3D12Device`.
        let alloc: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                .map_err(|e| self.note_win_error(context, &e))?;
        #[cfg(test)]
        self.allocators_created.fetch_add(1, Ordering::Relaxed);
        // SAFETY: freshly created allocator is exclusively owned by the returned encoder/pool slot.
        Ok((
            unsafe { SendCom::from_wrapper(alloc) },
            AllocatorTrimState::for_vendor(vendor_id),
        ))
    }

    pub(crate) fn acquire_command_list(
        &self,
        device: &ID3D12Device,
        allocator: &ID3D12CommandAllocator,
        context: &'static str,
    ) -> Result<SendCom<ID3D12GraphicsCommandList>, Dx12Error> {
        if self.is_removed() {
            self.trim();
            return Err(Dx12Error::DeviceLost(
                "command list requested after device loss".into(),
            ));
        }
        loop {
            let candidate = self.pop_pool(&self.lists, POOL_LISTS_NON_EMPTY);
            let Some(list) = candidate else {
                break;
            };
            // SAFETY: `list` is a closed direct command list whose prior submission completed on
            // the GPU, and `allocator` is an exclusively owned reset direct command allocator.
            match unsafe { list.Reset(allocator, None) } {
                Ok(()) => {
                    #[cfg(test)]
                    self.lists_reset.fetch_add(1, Ordering::Relaxed);
                    return Ok(list);
                }
                Err(e) => {
                    drop(list);
                    let err = self.note_win_error("Reset", &e);
                    if err.is_device_lost() {
                        return Err(err);
                    }
                }
            }
        }
        // SAFETY: create an open direct command list using the exclusively owned `allocator`.
        let list: ID3D12GraphicsCommandList =
            unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator, None) }
                .map_err(|e| self.note_win_error(context, &e))?;
        #[cfg(test)]
        self.lists_created.fetch_add(1, Ordering::Relaxed);
        // SAFETY: freshly created command list is exclusively owned and never aliased.
        Ok(unsafe { SendCom::from_wrapper(list) })
    }

    pub(crate) fn acquire_pair(
        &self,
        device: &ID3D12Device,
        alloc_context: &'static str,
        list_context: &'static str,
    ) -> Result<
        (
            SendCom<ID3D12CommandAllocator>,
            AllocatorTrimState,
            SendCom<ID3D12GraphicsCommandList>,
        ),
        Dx12Error,
    > {
        let (allocator, trim_state) =
            self.acquire_allocator(device, self.vendor_id, alloc_context)?;
        match self.acquire_command_list(device, &allocator, list_context) {
            Ok(list) => Ok((allocator, trim_state, list)),
            Err(err) => {
                self.release_allocator(device, allocator, trim_state, SubmissionStats::default());
                Err(err)
            }
        }
    }

    /// Returns a closed, GPU-completed (or never-submitted) direct command list to the pool.
    pub(crate) fn release_command_list(&self, list: SendCom<ID3D12GraphicsCommandList>) {
        if self.is_removed() {
            drop(list);
            self.trim();
            return;
        }
        let overflow = self.push_pool(&self.lists, POOL_LISTS_NON_EMPTY, list);
        drop(overflow);
        if self.is_removed() {
            self.trim();
        }
    }

    /// Drives `AllocatorTrimState`, resetting or recreating a retired allocator before pooling it.
    pub(crate) fn release_allocator(
        &self,
        device: &ID3D12Device,
        allocator: SendCom<ID3D12CommandAllocator>,
        mut trim_state: AllocatorTrimState,
        stats: SubmissionStats,
    ) {
        if self.is_removed() {
            drop(allocator);
            self.trim();
            return;
        }
        let effect = trim_state.step(AllocatorTrimEvent::Reset(stats));
        let ready = match effect {
            AllocatorTrimEffect::RecreateAllocator => {
                drop(allocator);
                // SAFETY: recreate cooled-down allocator on AMD/WARP so driver releases peak slabs.
                match unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) } {
                    Ok(fresh) => {
                        let _ = trim_state.step(AllocatorTrimEvent::Recreated);
                        #[cfg(test)]
                        self.allocators_created.fetch_add(1, Ordering::Relaxed);
                        // SAFETY: freshly created allocator is exclusively owned and pooled under a Mutex.
                        Some(unsafe { SendCom::from_wrapper(fresh) })
                    }
                    Err(e) => {
                        let _ = trim_state.step(AllocatorTrimEvent::RecreateFailed);
                        let _ = self.note_win_error("CreateCommandAllocator", &e);
                        None
                    }
                }
            }
            AllocatorTrimEffect::ResetInPlace | AllocatorTrimEffect::None => {
                // SAFETY: allocator belongs to a completed submission (or unused encoder).
                match unsafe { allocator.Reset() } {
                    Ok(()) => Some(allocator),
                    Err(e) => {
                        drop(allocator);
                        let _ = self.note_win_error("Reset", &e);
                        None
                    }
                }
            }
        };
        let overflow = ready.and_then(|alloc| {
            self.push_pool(&self.allocators, POOL_ALLOCATORS_NON_EMPTY, (alloc, trim_state))
        });
        drop(overflow);
        if self.is_removed() {
            self.trim();
        }
    }

    /// Closes an abandoned open never-submitted command list (dropping it if `Close` fails) before
    /// resetting and returning its backing allocator to the pool.
    pub(crate) fn release_abandoned_open(
        &self,
        device: &ID3D12Device,
        list: SendCom<ID3D12GraphicsCommandList>,
        allocator: SendCom<ID3D12CommandAllocator>,
        trim_state: AllocatorTrimState,
    ) {
        if self.is_removed() {
            drop(list);
            drop(allocator);
            self.trim();
            return;
        }
        // SAFETY: close an abandoned open command list before pooling or resetting `allocator`.
        match unsafe { list.Close() } {
            Ok(()) => self.release_command_list(list),
            Err(e) => {
                drop(list);
                let _ = self.note_win_error("Close", &e);
            }
        }
        self.release_allocator(device, allocator, trim_state, SubmissionStats::default());
    }

    #[cfg(test)]
    pub(crate) fn test_counters(&self) -> (u64, u64, u64) {
        (
            self.allocators_created.load(Ordering::Relaxed),
            self.lists_created.load(Ordering::Relaxed),
            self.lists_reset.load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub(crate) fn pool_lens(&self) -> (usize, usize) {
        (
            self.allocators
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len(),
            self.lists.lock().unwrap_or_else(|e| e.into_inner()).len(),
        )
    }

    #[cfg(test)]
    pub(crate) fn scratch_pool_len(&self) -> usize {
        self.scratches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}
