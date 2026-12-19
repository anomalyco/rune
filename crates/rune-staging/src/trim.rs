//! Residency snapshots and active/idle staging chunk trimming.

use std::sync::atomic::Ordering;

use crate::{Chunk, IDLE_KEEP_BYTES, IDLE_KEEP_CHUNKS, KEEP_CHUNKS, KeepGen, ReturnedQueue, Staging, StagingAtomics, oversized, ring};

/// Takes `chunks`, just drained from the returned queue, off its residency counters.
fn release(atomics: &StagingAtomics, chunks: &[Chunk]) {
    if chunks.is_empty() {
        return;
    }
    let bytes: u64 = chunks.iter().map(|c| c.buffer.size()).sum();
    atomics.counters.returned_bytes.fetch_sub(bytes, Ordering::Relaxed);
    atomics.counters.returned_chunks.fetch_sub(chunks.len(), Ordering::Relaxed);
}

impl ReturnedQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Vec<Chunk>>> {
        self.chunks.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn invalidate_normal_burst(&self, atomics: &StagingAtomics) {
        let _q = self.lock();
        atomics.normal_burst_gen.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn invalidate_normal_above_idle(&self, atomics: &StagingAtomics) {
        let _q = self.lock();
        atomics.normal_burst_gen.fetch_add(1, Ordering::Release);
        atomics.normal_active_gen.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn invalidate_oversized(&self, atomics: &StagingAtomics) {
        let _q = self.lock();
        atomics.oversized_gen.fetch_add(1, Ordering::Release);
    }

    /// Enqueues a returning chunk if the queue is still open and `keep` is still live under the
    /// returned lock, returning `Some(chunk)` to drop outside the lock otherwise.
    pub(crate) fn push(
        &self,
        atomics: &StagingAtomics,
        chunk: Chunk,
        done_size: u64,
        keep: Option<KeepGen>,
    ) -> Option<Chunk> {
        let mut q = self.lock();
        if keep.is_some_and(|k| !k.is_live(atomics)) {
            return Some(chunk);
        }
        let Some(chunks) = q.as_mut() else {
            return Some(chunk);
        };
        chunks.push(chunk);
        atomics.counters.returned_bytes.fetch_add(done_size, Ordering::Relaxed);
        atomics.counters.returned_chunks.fetch_add(1, Ordering::Relaxed);
        None
    }

    /// Drains all currently returned chunks in FIFO order into `out` (reusing its backing
    /// allocation by swapping with the internal queue buffer) and decrements residency counters.
    pub(crate) fn take(&self, atomics: &StagingAtomics, out: &mut Vec<Chunk>) {
        out.clear();
        let mut q = self.lock();
        let Some(chunks) = q.as_mut() else {
            return;
        };
        if chunks.is_empty() {
            return;
        }
        std::mem::swap(chunks, out);
        release(atomics, out);
    }

    /// Closes the returned queue on teardown and returns queued chunks to drop outside the lock.
    pub(crate) fn close(&self, atomics: &StagingAtomics) -> Vec<Chunk> {
        let mut q = self.lock();
        let Some(chunks) = q.take() else {
            return Vec::new();
        };
        release(atomics, &chunks);
        chunks
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        let q = self.lock();
        q.as_ref().is_none_or(Vec::is_empty)
    }
}

/// Logical backing-buffer residency snapshot for one [`Staging`] ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StagingResidency {
    /// Total logical GPU backing buffer bytes (active + free + oversized_free + returned + in_flight).
    pub allocated_bytes: u64,
    /// Bytes holding pending writes or actively referenced by in-flight GPU copies.
    pub used_bytes: u64,
    /// Bytes in active mapped chunks with pending writes (cannot be evicted before flush).
    pub pinned_bytes: u64,
    /// Bytes in reusable idle chunks (free + oversized_free + returned) reclaimable by `trim()`.
    pub evictable_bytes: u64,
    /// Bytes in chunks submitted to the GPU and awaiting completion/remapping.
    pub in_flight_bytes: u64,
    /// Total distinct staging chunk allocations currently tracked.
    pub allocations: u32,
}

impl Staging {
    /// Snapshots current logical staging-buffer residency with zero heap allocation.
    pub fn residency(&self) -> StagingResidency {
        let counters = &self.shared.atomics.counters;
        let s = self.lock();
        let mut out = StagingResidency::default();
        for c in &s.active {
            let size = c.buffer.size();
            out.allocated_bytes = out.allocated_bytes.saturating_add(size);
            out.used_bytes = out.used_bytes.saturating_add(c.used.min(size));
            out.pinned_bytes = out.pinned_bytes.saturating_add(size);
            out.allocations = out.allocations.saturating_add(1);
        }
        for c in s.free.iter().chain(s.oversized_free.iter()) {
            let size = c.buffer.size();
            out.allocated_bytes = out.allocated_bytes.saturating_add(size);
            out.evictable_bytes = out.evictable_bytes.saturating_add(size);
            out.allocations = out.allocations.saturating_add(1);
        }
        let returned_bytes = counters.returned_bytes.load(Ordering::Relaxed);
        let returned_chunks = counters.returned_chunks.load(Ordering::Relaxed);
        out.allocated_bytes = out.allocated_bytes.saturating_add(returned_bytes);
        out.evictable_bytes = out.evictable_bytes.saturating_add(returned_bytes);
        out.allocations = out.allocations.saturating_add(returned_chunks.min(u32::MAX as usize) as u32);
        let in_flight_bytes = counters.in_flight_bytes.load(Ordering::Relaxed);
        let in_flight_chunks = counters.in_flight_chunks.load(Ordering::Relaxed);
        out.allocated_bytes = out.allocated_bytes.saturating_add(in_flight_bytes);
        out.used_bytes = out.used_bytes.saturating_add(in_flight_bytes);
        out.in_flight_bytes = out.in_flight_bytes.saturating_add(in_flight_bytes);
        out.allocations = out.allocations.saturating_add(in_flight_chunks.min(u32::MAX as usize) as u32);
        out
    }

    /// Frees the chunks kept for reuse, those the GPU has handed back included; the next write
    /// makes a new one. Chunks holding pending writes stay.
    pub fn trim(&self) {
        self.with_locked(|s, atomics, returned, retired| {
            if matches!(
                ring::step(&mut s.normal, ring::Event::TrimAll),
                Some(ring::Effect::InvalidateAboveIdle)
            ) {
                returned.invalidate_normal_above_idle(atomics);
            }
            s.step_oversized_no_receive(atomics, returned, oversized::Event::Trim, retired);
            returned.take(atomics, &mut s.returned_scratch);
            retired.append(&mut s.returned_scratch);
            s.returned_scratch = Vec::new();
            retired.append(&mut s.free);
        });
    }

    /// Frees retained oversized (> `KEEP_CHUNK_MAX`) chunks, resets the oversized pool, transitions
    /// the normal ring to `SmallActive`, invalidates in-flight `> IDLE_KEEP_BYTES` (256 KiB–2 MiB)
    /// returns so they drop on completion, and trims idle normal chunks down to
    /// `IDLE_KEEP_CHUNKS` / `IDLE_KEEP_BYTES` (1 chunk, 128 KiB total).
    pub fn trim_oversized(&self) {
        self.trim_oversized_for(false);
    }

    /// Like [`Self::trim_oversized`], additionally dropping the final idle `128 KiB` chunk when
    /// `shared_textures` is `true` for this device (Apple Silicon unified memory with in-place
    /// shared-texture writes): idle free/returned chunks release to `0 B` immediately and
    /// in-flight chunks drop once retired via `ring::Event::TrimAll`.
    pub fn trim_oversized_for(&self, shared_textures: bool) {
        let drop_idle_chunk = shared_textures;
        self.with_locked(|s, atomics, returned, retired| {
            let event = if drop_idle_chunk { ring::Event::TrimAll } else { ring::Event::SoftTrim };
            if matches!(ring::step(&mut s.normal, event), Some(ring::Effect::InvalidateAboveIdle)) {
                returned.invalidate_normal_above_idle(atomics);
            }
            s.step_oversized_no_receive(atomics, returned, oversized::Event::Trim, retired);
            returned.take(atomics, &mut s.returned_scratch);
            if drop_idle_chunk {
                retired.append(&mut s.returned_scratch);
                retired.append(&mut s.free);
                s.returned_scratch = Vec::new();
            } else {
                for mut chunk in s.returned_scratch.drain(..) {
                    if chunk.buffer.size() <= IDLE_KEEP_BYTES {
                        chunk.used = 0;
                        s.free.push(chunk);
                    } else {
                        retired.push(chunk);
                    }
                }
                if s.returned_scratch.capacity() > KEEP_CHUNKS {
                    s.returned_scratch.shrink_to(KEEP_CHUNKS);
                }
                ring::trim_free(&mut s.free, IDLE_KEEP_CHUNKS, IDLE_KEEP_BYTES, retired);
            }
        });
    }
}
