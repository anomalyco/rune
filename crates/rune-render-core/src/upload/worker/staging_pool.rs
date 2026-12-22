//! Per-device pool of reusable `MAP_WRITE | COPY_SRC` staging buffers for batched image uploads.
//!
//! Each [`super::ImageUploadWorker`] (one per GPU device) retains at most [`MAX_POOLED_BUFFERS`]
//! power-of-two staging buffers in `[MIN_BATCH_STAGING_BYTES, MAX_BATCH_STAGING_BYTES]`, keyed in
//! a side-table registry by `(device_key, tail_pool_addr)` so buffers from one device (or a lost
//! worker) can never be handed to another and [`super::ImageUploadWorker`] stays zero-overhead
//! when idle or on unified-memory `Shared` backends.
//!
//! Buffers are acquired pre-mapped (`mapped_at_creation: true` on allocation, and remapped via
//! `CommandEncoder::map_buffer_on_submit(..., MapMode::Write, ..)` on submit). Callbacks hold only
//! a [`Weak`] handle to the pool plus the `trim_gen` snapshot observed under the pool mutex at
//! acquisition, so teardown or rest eviction drops retained buffers strictly outside all mutexes
//! and any in-flight completion drops on arrival (`0` retained buffers at rest).

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use super::batch::MAX_BATCH_STAGING_BYTES;

/// Minimum power-of-two pooled batch staging buffer size (`256 KiB`).
pub(super) const MIN_BATCH_STAGING_BYTES: usize = 256 * 1024;
/// Maximum number of idle pooled staging buffers retained per device worker.
pub(super) const MAX_POOLED_BUFFERS: usize = 2;

const _: () = assert!(MIN_BATCH_STAGING_BYTES.is_power_of_two());
const _: () = assert!(MAX_BATCH_STAGING_BYTES.is_power_of_two());
const _: () = assert!(MIN_BATCH_STAGING_BYTES <= MAX_BATCH_STAGING_BYTES);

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
    buffers: Vec<(usize, B)>,
}

impl<B> PoolInner<B> {
    fn new() -> Self {
        Self { buffers: Vec::new() }
    }

    fn pop_fitting(&mut self, buf_len: usize) -> Option<(usize, B)> {
        if buf_len == 0 || buf_len > MAX_BATCH_STAGING_BYTES {
            return None;
        }
        // Clamp the 2x ceiling to `MIN_BATCH_STAGING_BYTES` so sub-128 KiB batches reuse an idle
        // 256 KiB floor buffer instead of allocating an identical duplicate.
        let max_fit = buf_len.saturating_mul(2).max(MIN_BATCH_STAGING_BYTES);
        let idx = self
            .buffers
            .iter()
            .enumerate()
            .filter(|(_, (size, _))| *size >= buf_len && *size <= max_fit)
            .min_by_key(|(_, (size, _))| *size)
            .map(|(i, _)| i)?;
        Some(self.buffers.swap_remove(idx))
    }

    fn push(&mut self, size: usize, buffer: B) -> Option<B> {
        if self.buffers.len() >= MAX_POOLED_BUFFERS {
            return Some(buffer);
        }
        self.buffers.push((size, buffer));
        None
    }

    fn take_all(&mut self) -> Vec<(usize, B)> {
        std::mem::take(&mut self.buffers)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.buffers.len()
    }
}

/// Bounded per-worker pool of idle pre-mapped staging buffers guarded by a monotonic `trim_gen`.
///
/// The internal mutex is a strict leaf lock: it is never held while creating or dropping buffers,
/// acquiring registry locks, or invoking GPU backend methods.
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
    /// concurrent [`Self::drain`] calls.
    pub(super) fn pop_or_gen(&self, buf_len: usize) -> (Option<(usize, B)>, u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let trim_gen = self.trim_gen.load(Ordering::Acquire);
        (inner.pop_fitting(buf_len), trim_gen)
    }

    /// Returns a remapped buffer when `expected_gen` still matches and capacity remains, dropping
    /// any rejected buffer strictly outside the pool mutex.
    pub(super) fn recycle(&self, size: usize, buffer: B, expected_gen: u64) {
        if self.trim_gen.load(Ordering::Acquire) != expected_gen {
            return;
        }
        let rejected = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if self.trim_gen.load(Ordering::Acquire) != expected_gen {
                Some(buffer)
            } else {
                inner.push(size, buffer)
            }
        };
        drop(rejected);
    }

    /// Bumps `trim_gen` under the pool mutex so any in-flight completion drops on arrival, and
    /// drains every idle buffer for drop strictly outside the mutex.
    pub(super) fn drain(&self) {
        let drained = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            self.trim_gen.fetch_add(1, Ordering::AcqRel);
            inner.take_all()
        };
        drop(drained);
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    #[cfg(test)]
    pub(super) fn is_lock_free(&self) -> bool {
        self.inner.try_lock().is_ok()
    }
}

/// Process-wide registry mapping each active worker's [`PoolKey`] to its own [`BatchStagingPool`].
///
/// The registry mutex is always released before locking any [`BatchStagingPool`] or dropping
/// buffers, keeping lock order acyclic with zero nesting.
pub(super) struct PoolRegistry<B = rune_gpu::Buffer> {
    entries: Mutex<Vec<(PoolKey, Arc<BatchStagingPool<B>>)>>,
}

impl<B> PoolRegistry<B> {
    pub(super) const fn new() -> Self {
        Self { entries: Mutex::new(Vec::new()) }
    }

    pub(super) fn get_or_insert(&self, key: PoolKey) -> Arc<BatchStagingPool<B>> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, pool)) = entries.iter().find(|(k, _)| *k == key) {
            return Arc::clone(pool);
        }
        let pool = Arc::new(BatchStagingPool::new());
        entries.push((key, Arc::clone(&pool)));
        pool
    }

    pub(super) fn remove_and_drain(&self, key: PoolKey) {
        let removed = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let pool = entries
                .iter()
                .position(|(k, _)| *k == key)
                .map(|idx| entries.swap_remove(idx).1);
            if entries.is_empty() && entries.capacity() > 8 {
                entries.shrink_to_fit();
            }
            pool
        };
        if let Some(pool) = removed {
            pool.drain();
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    #[cfg(test)]
    pub(super) fn is_lock_free(&self) -> bool {
        self.entries.try_lock().is_ok()
    }
}

static STAGING_POOLS: PoolRegistry<rune_gpu::Buffer> = PoolRegistry::new();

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
    /// Schedules the buffer to remap for writing once `encoder`'s submission completes and return
    /// to its pool if `res.is_ok()` and `trim_gen` still matches (no-op for unpooled leases).
    pub(super) fn recycle_on_submit(self, encoder: &mut rune_gpu::CommandEncoder) {
        let Some(target) = self.return_target else {
            return;
        };
        let buffer = self.buffer;
        let ret = buffer.clone();
        encoder.map_buffer_on_submit(&buffer, rune_gpu::MapMode::Write, .., move |res| {
            if res.is_ok()
                && let Some(pool) = target.pool.upgrade()
            {
                pool.recycle(target.size, ret, target.trim_gen);
            }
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
/// Requests above [`MAX_BATCH_STAGING_BYTES`] or whose bucket exceeds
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
    let pool = STAGING_POOLS.get_or_insert(key);
    let (reused, trim_gen) = pool.pop_or_gen(buf_len);
    let weak = Arc::downgrade(&pool);
    drop(pool);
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

/// Removes `key`'s pool entry (if any), bumps its `trim_gen`, and drops all idle buffers strictly
/// outside all mutexes.
pub(super) fn remove_and_drain(key: PoolKey) {
    STAGING_POOLS.remove_and_drain(key);
}
