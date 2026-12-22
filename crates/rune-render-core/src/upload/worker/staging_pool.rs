//! Per-device pool of reusable `MAP_WRITE | COPY_SRC` staging buffers for batched image uploads.
//!
//! Each [`super::ImageUploadWorker`] (one per GPU device) retains at most [`MAX_POOLED_BUFFERS`]
//! idle power-of-two staging buffers in `[MIN_BATCH_STAGING_BYTES, MAX_BATCH_STAGING_BYTES]` and
//! tracks at most [`MAX_IN_FLIGHT_BUFFERS`] submitted buffers awaiting remap, keyed in a
//! side-table registry by `(device_key, tail_pool_addr)` so buffers from one device (or a lost
//! worker) can never be handed to another and [`super::ImageUploadWorker`] stays zero-overhead
//! when idle or on unified-memory `Shared` backends.
//!
//! To avoid `Device -> callback queue -> Buffer -> Arc<Device>` reference cycles on teardown,
//! `CommandEncoder::map_buffer_on_submit` callbacks capture only an [`InFlightTicket`] holding a
//! [`Weak`] pool handle plus `(trim_gen, slot_id)` — never a strong `Buffer` or `Device`. When
//! `remove_and_drain` discards a non-empty `in_flight` list, the registry remembers the key so
//! `finish_shutdown` tells `shutdown_and_join` to poll the device and drain backend-retained map
//! callbacks (Vulkan/Noop) before dropping `Device`. All buffer drops occur strictly outside
//! mutexes.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use super::batch::MAX_BATCH_STAGING_BYTES;

/// Minimum power-of-two pooled batch staging buffer size (`256 KiB`).
pub(super) const MIN_BATCH_STAGING_BYTES: usize = 256 * 1024;
/// Maximum number of idle pooled staging buffers retained per device worker.
pub(super) const MAX_POOLED_BUFFERS: usize = 2;
/// Maximum number of submitted staging buffers tracked awaiting `map_buffer_on_submit`.
pub(super) const MAX_IN_FLIGHT_BUFFERS: usize = 4;

const _: () = assert!(MIN_BATCH_STAGING_BYTES.is_power_of_two());
const _: () = assert!(MAX_BATCH_STAGING_BYTES.is_power_of_two());
const _: () = assert!(MIN_BATCH_STAGING_BYTES <= MAX_BATCH_STAGING_BYTES);
const _: () = assert!(MAX_POOLED_BUFFERS >= 1);
const _: () = assert!(MAX_IN_FLIGHT_BUFFERS >= 1);

/// Move-invariant identity of a live [`super::ImageUploadWorker`] (`(device_key, tail_pool_addr)`).
pub(super) type PoolKey = (u64, usize);

/// Returns the power-of-two pooled allocation size clamped to `[256 KiB, 8 MiB]`, or `None` when
/// `buf_len` is empty or exceeds [`MAX_BATCH_STAGING_BYTES`] (one-shot unpooled fallback).
#[inline]
pub(super) fn bucket_size(buf_len: usize) -> Option<usize> {
    if buf_len == 0 || buf_len > MAX_BATCH_STAGING_BYTES {
        return None;
    }
    Some(buf_len.next_power_of_two().clamp(MIN_BATCH_STAGING_BYTES, MAX_BATCH_STAGING_BYTES))
}

struct PoolInner<B> {
    idle: Vec<(usize, B)>,
    in_flight: Vec<(u64, usize, B)>,
    next_slot_id: u64,
    closed: bool,
}

impl<B> PoolInner<B> {
    fn new() -> Self {
        Self { idle: Vec::new(), in_flight: Vec::new(), next_slot_id: 1, closed: false }
    }

    fn pop_fitting(&mut self, buf_len: usize) -> Option<(usize, B)> {
        if self.closed || buf_len == 0 || buf_len > MAX_BATCH_STAGING_BYTES {
            return None;
        }
        // Clamp the 2x ceiling to `MIN_BATCH_STAGING_BYTES` so sub-128 KiB batches reuse an idle
        // 256 KiB floor buffer instead of allocating an identical duplicate.
        let max_fit = buf_len.saturating_mul(2).max(MIN_BATCH_STAGING_BYTES);
        let idx = self
            .idle
            .iter()
            .enumerate()
            .filter(|(_, (size, _))| *size >= buf_len && *size <= max_fit)
            .min_by_key(|(_, (size, _))| *size)
            .map(|(i, _)| i)?;
        Some(self.idle.swap_remove(idx))
    }

    /// Appends `buffer` to `idle`, evicting and returning the oldest idle buffer when full so two
    /// unsuitable cached buffers cannot block a new size class indefinitely.
    fn push_idle(&mut self, size: usize, buffer: B) -> Option<B> {
        if self.closed {
            return Some(buffer);
        }
        let evicted = if self.idle.len() >= MAX_POOLED_BUFFERS {
            Some(self.idle.remove(0).1)
        } else {
            None
        };
        self.idle.push((size, buffer));
        evicted
    }

    fn take_in_flight(&mut self, slot_id: u64) -> Option<(usize, B)> {
        let idx = self.in_flight.iter().position(|(id, _, _)| *id == slot_id)?;
        let (_, size, buffer) = self.in_flight.swap_remove(idx);
        Some((size, buffer))
    }
}

/// Bounded per-worker pool of idle and in-flight staging buffers guarded by a monotonic `trim_gen`.
///
/// The internal mutex is a strict leaf lock (lock order: `PoolRegistry::state ->
/// BatchStagingPool::inner`): it is never held while creating or dropping buffers, acquiring
/// registry locks, or invoking GPU backend methods.
pub(super) struct BatchStagingPool<B = rune_gpu::Buffer> {
    trim_gen: AtomicU64,
    inner: Mutex<PoolInner<B>>,
}

impl<B> BatchStagingPool<B> {
    pub(super) fn new() -> Self {
        Self {
            trim_gen: AtomicU64::new(0),
            inner: Mutex::new(PoolInner::new()),
        }
    }

    /// Pops the smallest fitting idle buffer (`buf_len <= size <= max(2 * buf_len, 256 KiB)`) and
    /// returns the current `trim_gen` observed under the pool mutex so callers linearize with
    /// concurrent drains.
    pub(super) fn pop_or_gen(&self, buf_len: usize) -> (Option<(usize, B)>, u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let trim_gen = self.trim_gen.load(Ordering::Acquire);
        (inner.pop_fitting(buf_len), trim_gen)
    }

    /// Records `buffer` as in-flight awaiting remap when `expected_gen` still matches and fewer
    /// than [`MAX_IN_FLIGHT_BUFFERS`] entries are active, dropping rejected buffers outside the
    /// pool mutex and returning `None` so the caller skips registering a recycle callback.
    pub(super) fn register_in_flight(
        &self,
        size: usize,
        buffer: B,
        expected_gen: u64,
    ) -> Option<u64> {
        let (slot_id, rejected) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.closed
                || self.trim_gen.load(Ordering::Acquire) != expected_gen
                || inner.in_flight.len() >= MAX_IN_FLIGHT_BUFFERS
            {
                (None, Some(buffer))
            } else {
                let slot_id = inner.next_slot_id;
                inner.next_slot_id = inner.next_slot_id.wrapping_add(1);
                inner.in_flight.push((slot_id, size, buffer));
                (Some(slot_id), None)
            }
        };
        drop(rejected);
        slot_id
    }

    /// Completes an in-flight buffer: moves `slot_id` into `idle` when `ok` is true and
    /// `expected_gen` still matches (evicting the oldest idle buffer when full), dropping any
    /// rejected or evicted buffer strictly outside the pool mutex.
    pub(super) fn complete_in_flight(&self, slot_id: u64, expected_gen: u64, ok: bool) {
        let dropped = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some((size, buffer)) = inner.take_in_flight(slot_id) else {
                return;
            };
            if ok && !inner.closed && self.trim_gen.load(Ordering::Acquire) == expected_gen {
                inner.push_idle(size, buffer)
            } else {
                Some(buffer)
            }
        };
        drop(dropped);
    }

    fn take_drained(&self, close: bool) -> (Vec<(usize, B)>, Vec<(u64, usize, B)>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if close {
            inner.closed = true;
        }
        self.trim_gen.fetch_add(1, Ordering::AcqRel);
        (std::mem::take(&mut inner.idle), std::mem::take(&mut inner.in_flight))
    }

    #[cfg(test)]
    pub(super) fn drain(&self) -> bool {
        let (idle, in_flight) = self.take_drained(false);
        let had_in_flight = !in_flight.is_empty();
        drop((idle, in_flight));
        had_in_flight
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).idle.len()
    }

    #[cfg(test)]
    pub(super) fn in_flight_len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).in_flight.len()
    }

    #[cfg(test)]
    pub(super) fn is_lock_free(&self) -> bool {
        self.inner.try_lock().is_ok()
    }
}

struct RegistryState<B> {
    entries: Vec<(PoolKey, Arc<BatchStagingPool<B>>)>,
    /// Keys whose pool was drained while `in_flight` was non-empty; consumed by `finish_shutdown`.
    pending_poll: Vec<PoolKey>,
}

fn take_entry<B>(
    entries: &mut Vec<(PoolKey, Arc<BatchStagingPool<B>>)>,
    key: PoolKey,
) -> Option<Arc<BatchStagingPool<B>>> {
    let pool = entries.iter().position(|(k, _)| *k == key).map(|idx| entries.swap_remove(idx).1);
    if entries.is_empty() && entries.capacity() > 8 {
        entries.shrink_to_fit();
    }
    pool
}

/// Process-wide registry mapping each active worker's [`PoolKey`] to its own [`BatchStagingPool`].
///
/// Buffer drops always happen strictly after releasing both the registry and pool mutexes.
pub(super) struct PoolRegistry<B = rune_gpu::Buffer> {
    state: Mutex<RegistryState<B>>,
}

impl<B> PoolRegistry<B> {
    pub(super) const fn new() -> Self {
        Self {
            state: Mutex::new(RegistryState { entries: Vec::new(), pending_poll: Vec::new() }),
        }
    }

    /// Atomically looks up (or creates) `key`'s pool, pops the smallest fitting idle buffer, and
    /// captures `trim_gen` under `state -> inner` so a concurrent removal cannot detach the pool
    /// between lookup and generation capture.
    fn acquire_entry(
        &self,
        key: PoolKey,
        buf_len: usize,
    ) -> (Weak<BatchStagingPool<B>>, Option<(usize, B)>, u64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let pool = if let Some((_, pool)) = st.entries.iter().find(|(k, _)| *k == key) {
            Arc::clone(pool)
        } else {
            let pool = Arc::new(BatchStagingPool::new());
            st.entries.push((key, Arc::clone(&pool)));
            pool
        };
        let (reused, trim_gen) = pool.pop_or_gen(buf_len);
        (Arc::downgrade(&pool), reused, trim_gen)
    }

    #[cfg(test)]
    pub(super) fn get_or_insert(&self, key: PoolKey) -> Arc<BatchStagingPool<B>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, pool)) = st.entries.iter().find(|(k, _)| *k == key) {
            return Arc::clone(pool);
        }
        let pool = Arc::new(BatchStagingPool::new());
        st.entries.push((key, Arc::clone(&pool)));
        pool
    }

    pub(super) fn remove_and_drain(&self, key: PoolKey) {
        self.remove_inner(key, true);
    }

    /// Removes and drains `key`'s pool and consumes any recorded pending-poll marker, returning
    /// `true` when at least one `map_buffer_on_submit` callback may still be queued on the device.
    pub(super) fn finish_shutdown(&self, key: PoolKey) -> bool {
        self.remove_inner(key, false)
    }

    fn remove_inner(&self, key: PoolKey, keep_pending_poll: bool) -> bool {
        let (had_in_flight, was_pending, to_drop) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (had, to_drop) = match take_entry(&mut st.entries, key) {
                Some(pool) => {
                    let (idle, in_flight) = pool.take_drained(true);
                    (!in_flight.is_empty(), Some((idle, in_flight, pool)))
                }
                None => (false, None),
            };
            let was_pending = if keep_pending_poll {
                if had && !st.pending_poll.contains(&key) {
                    st.pending_poll.push(key);
                }
                false
            } else {
                let prev = if let Some(idx) = st.pending_poll.iter().position(|k| *k == key) {
                    st.pending_poll.swap_remove(idx);
                    true
                } else {
                    false
                };
                if st.pending_poll.is_empty() && st.pending_poll.capacity() > 8 {
                    st.pending_poll.shrink_to_fit();
                }
                prev
            };
            (had, was_pending, to_drop)
        };
        drop(to_drop);
        had_in_flight || was_pending
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).entries.len()
    }

    #[cfg(test)]
    pub(super) fn pending_poll_len(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).pending_poll.len()
    }

    #[cfg(test)]
    pub(super) fn is_lock_free(&self) -> bool {
        self.state.try_lock().is_ok()
    }
}

static STAGING_POOLS: PoolRegistry<rune_gpu::Buffer> = PoolRegistry::new();

/// Weak-only completion token moved into `CommandEncoder::map_buffer_on_submit` callbacks so the
/// backend's callback queue never retains a strong `Buffer` or `Device` through our closure.
/// Dropping the token without invocation (for example an unsubmitted encoder) releases the slot.
struct InFlightTicket {
    pool: Weak<BatchStagingPool>,
    trim_gen: u64,
    slot_id: u64,
    completed: bool,
}

impl InFlightTicket {
    fn complete(&mut self, ok: bool) {
        self.completed = true;
        if let Some(pool) = self.pool.upgrade() {
            pool.complete_in_flight(self.slot_id, self.trim_gen, ok);
        }
    }
}

impl Drop for InFlightTicket {
    fn drop(&mut self) {
        if !self.completed
            && let Some(pool) = self.pool.upgrade()
        {
            pool.complete_in_flight(self.slot_id, self.trim_gen, false);
        }
    }
}

struct ReturnTarget {
    pool: Weak<BatchStagingPool>,
    size: usize,
    trim_gen: u64,
}

/// Checked-out write-mapped staging buffer for one `flush_staged_batch` submission.
///
/// Dropping the lease without calling [`Self::recycle_on_submit`] (for example on staging failure
/// or worker shutdown) releases the buffer without returning it to the pool.
pub(super) struct StagingLease {
    pub(super) buffer: rune_gpu::Buffer,
    return_target: Option<ReturnTarget>,
}

impl StagingLease {
    /// Registers the buffer in `pool.in_flight` and schedules a weak-only remap callback on
    /// `encoder` (no-op for unpooled leases, drained pools, or when `MAX_IN_FLIGHT_BUFFERS` is full).
    pub(super) fn recycle_on_submit(self, encoder: &mut rune_gpu::CommandEncoder) {
        let Some(target) = self.return_target else {
            return;
        };
        let Some(pool) = target.pool.upgrade() else {
            return;
        };
        let buffer = self.buffer;
        let Some(slot_id) = pool.register_in_flight(target.size, buffer.clone(), target.trim_gen)
        else {
            return;
        };
        drop(pool);
        let mut ticket = InFlightTicket {
            pool: target.pool,
            trim_gen: target.trim_gen,
            slot_id,
            completed: false,
        };
        encoder.map_buffer_on_submit(&buffer, rune_gpu::MapMode::Write, .., move |res| {
            ticket.complete(res.is_ok());
        });
    }
}

fn create_staging_buffer(
    device: &rune_gpu::Device,
    size: usize,
    usage: rune_gpu::BufferUsages,
) -> rune_gpu::Buffer {
    device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("rune image batch staging"),
        size: size as u64,
        usage,
        mapped_at_creation: true,
    })
}

/// Acquires a write-mapped staging buffer of at least `buf_len` bytes for `key`, reusing the
/// smallest fitting idle pooled buffer or allocating a power-of-two buffer strictly outside locks.
///
/// Requests above [`MAX_BATCH_STAGING_BYTES`] or whose rounded bucket exceeds
/// `device.limits().max_buffer_size` fall back to a one-shot unpooled `COPY_SRC` buffer.
pub(super) fn acquire(
    key: PoolKey,
    device: &rune_gpu::Device,
    buf_len: usize,
) -> StagingLease {
    let max_buffer_size = usize::try_from(device.limits().max_buffer_size).unwrap_or(usize::MAX);
    let Some(target) = bucket_size(buf_len).filter(|&sz| sz <= max_buffer_size) else {
        return StagingLease {
            buffer: create_staging_buffer(device, buf_len, rune_gpu::BufferUsages::COPY_SRC),
            return_target: None,
        };
    };
    let (weak, reused, trim_gen) = STAGING_POOLS.acquire_entry(key, buf_len);
    let (size, buffer) = reused.unwrap_or_else(|| {
        (
            target,
            create_staging_buffer(
                device,
                target,
                rune_gpu::BufferUsages::MAP_WRITE | rune_gpu::BufferUsages::COPY_SRC,
            ),
        )
    });
    StagingLease {
        buffer,
        return_target: Some(ReturnTarget { pool: weak, size, trim_gen }),
    }
}

/// Removes `key`'s pool entry (if any), bumps its `trim_gen`, and drops all idle and in-flight
/// buffers strictly outside all mutexes, recording a pending-poll marker if `in_flight` was
/// non-empty.
pub(super) fn remove_and_drain(key: PoolKey) {
    STAGING_POOLS.remove_and_drain(key);
}

/// Finalizes shutdown for `key`: removes/drains any remaining pool entry, clears any pending-poll
/// marker, and returns `true` if a `map_buffer_on_submit` callback may still be pending on `Device`.
pub(super) fn finish_shutdown(key: PoolKey) -> bool {
    STAGING_POOLS.finish_shutdown(key)
}
