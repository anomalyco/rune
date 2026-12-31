//! Residency snapshots and active/idle staging chunk trimming.

use std::sync::atomic::Ordering;

use crate::{Chunk, IDLE_KEEP_BYTES, IDLE_KEEP_CHUNKS, Inner, KEEP_CHUNK_MAX, KEEP_CHUNKS, KeepGen, ReturnedQueue, Staging, StagingAtomics, oversized, ring};

/// Takes `chunks`, just drained from the returned queue, off its residency counters.
fn release(atomics: &StagingAtomics, chunks: &[Chunk]) {
    if chunks.is_empty() {
        return;
    }
    let bytes: u64 = chunks.iter().map(|c| c.buffer.size()).sum();
    atomics.counters.returned_bytes.fetch_sub(bytes, Ordering::Relaxed);
    atomics.counters.returned_chunks.fetch_sub(chunks.len(), Ordering::Relaxed);
}

/// Open state of [`ReturnedQueue`], owning both returned chunks and in-flight recyclable chunks
/// so `map_buffer_on_submit` callbacks capture only a `u64` ticket and never retain a
/// `rune_gpu::Buffer` (or its backing GPU device) past `StagingShared::drop`.
#[derive(Default)]
pub(crate) struct ReturnedState {
    chunks: Vec<Chunk>,
    in_flight: Vec<(u64, Chunk)>,
    next_id: u64,
}

impl ReturnedQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<ReturnedState>> {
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

    /// Parks a recyclable chunk while its `map_buffer_on_submit` callback is in flight, returning
    /// its ticket ID (or pushing `chunk` onto `retired` to drop outside the lock if closed).
    pub(crate) fn park_in_flight(&self, chunk: Chunk, retired: &mut Vec<Chunk>) -> Option<u64> {
        let mut q = self.lock();
        let Some(st) = q.as_mut() else {
            retired.push(chunk);
            return None;
        };
        let id = st.next_id;
        st.next_id = st.next_id.wrapping_add(1);
        st.in_flight.push((id, chunk));
        Some(id)
    }

    /// Moves a completed in-flight chunk into the returned queue when `keep` is still live, or
    /// returns `Some(chunk)` to drop outside the lock if invalidated.
    pub(crate) fn complete_in_flight(
        &self,
        atomics: &StagingAtomics,
        id: u64,
        done_size: u64,
        keep: Option<KeepGen>,
    ) -> Option<Chunk> {
        let mut q = self.lock();
        let st = q.as_mut()?;
        let pos = st.in_flight.iter().position(|(k, _)| *k == id)?;
        let (_, chunk) = st.in_flight.swap_remove(pos);
        if keep.is_some_and(|k| !k.is_live(atomics)) {
            return Some(chunk);
        }
        st.chunks.push(chunk);
        atomics.counters.returned_bytes.fetch_add(done_size, Ordering::Relaxed);
        atomics.counters.returned_chunks.fetch_add(1, Ordering::Relaxed);
        None
    }

    /// Removes an uncompleted in-flight chunk (dropped encoder or failed map) so the caller can
    /// drop it outside the lock.
    pub(crate) fn take_in_flight(&self, id: u64) -> Option<Chunk> {
        let mut q = self.lock();
        let st = q.as_mut()?;
        let pos = st.in_flight.iter().position(|(k, _)| *k == id)?;
        Some(st.in_flight.swap_remove(pos).1)
    }

    /// Heap capacity in bytes held by the returned and in-flight chunk vectors.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.lock().as_ref().map_or(0, |st| {
            let returned = st.chunks.capacity().saturating_mul(std::mem::size_of::<Chunk>());
            let in_flight =
                st.in_flight.capacity().saturating_mul(std::mem::size_of::<(u64, Chunk)>());
            returned.saturating_add(in_flight)
        })
    }

    /// Enqueues a returning chunk if the queue is still open and `keep` is still live under the
    /// returned lock, returning `Some(chunk)` to drop outside the lock otherwise.
    #[cfg(test)]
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
        let Some(st) = q.as_mut() else {
            return Some(chunk);
        };
        st.chunks.push(chunk);
        atomics.counters.returned_bytes.fetch_add(done_size, Ordering::Relaxed);
        atomics.counters.returned_chunks.fetch_add(1, Ordering::Relaxed);
        None
    }

    /// Drains all currently returned chunks in FIFO order into `out` (reusing its backing
    /// allocation by swapping with the internal queue buffer) and decrements residency counters.
    pub(crate) fn take(&self, atomics: &StagingAtomics, out: &mut Vec<Chunk>) {
        out.clear();
        let mut q = self.lock();
        let Some(st) = q.as_mut() else {
            return;
        };
        if st.chunks.is_empty() {
            return;
        }
        std::mem::swap(&mut st.chunks, out);
        release(atomics, out);
    }

    /// Closes the returned queue on teardown and returns queued and in-flight chunks to drop
    /// outside the lock.
    pub(crate) fn close(&self, atomics: &StagingAtomics) -> Vec<Chunk> {
        let mut q = self.lock();
        let Some(mut st) = q.take() else {
            return Vec::new();
        };
        release(atomics, &st.chunks);
        st.chunks.extend(st.in_flight.into_iter().map(|(_, chunk)| chunk));
        st.chunks
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        let q = self.lock();
        q.as_ref().is_none_or(|st| st.chunks.is_empty())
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
            atomics.heavy_active.store(false, Ordering::Release);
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
            atomics.heavy_active.store(false, Ordering::Release);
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

impl Inner {
    /// Steps the normal-ring retention state machine on a flush, updates `heavy_active`, and
    /// applies any `TrimToBurst` / `TrimToSmallActive` effect. Returns the new `keep_chunk_max`.
    pub(crate) fn step_normal_flush(
        &mut self,
        uploaded_bytes: u64,
        atomics: &StagingAtomics,
        returned: &ReturnedQueue,
        retired: &mut Vec<Chunk>,
    ) -> u64 {
        let active_normal_bytes: u64 = self
            .active
            .iter()
            .map(|c| c.buffer.size())
            .filter(|&s| s <= KEEP_CHUNK_MAX)
            .sum();
        let normal_live_bytes = active_normal_bytes
            .saturating_add(atomics.counters.normal_in_flight_bytes.load(Ordering::Relaxed));
        let effect = ring::step(
            &mut self.normal,
            ring::Event::Flush { uploaded_bytes, normal_live_bytes },
        );
        atomics.heavy_active.store(self.normal.is_heavy(), Ordering::Release);
        let keep_chunk_max = self.normal.keep_chunk_max();
        match effect {
            Some(ring::Effect::TrimToSmallActive) => {
                returned.invalidate_normal_burst(atomics);
                self.receive(atomics, returned, retired);
                ring::trim_active_free(
                    &mut self.free,
                    &mut self.active,
                    self.normal.keep_bytes(),
                    keep_chunk_max,
                    retired,
                );
            }
            Some(ring::Effect::TrimToBurst) => {
                self.receive(atomics, returned, retired);
                ring::trim_active_free(
                    &mut self.free,
                    &mut self.active,
                    self.normal.keep_bytes(),
                    keep_chunk_max,
                    retired,
                );
            }
            Some(ring::Effect::InvalidateAboveIdle) | None => {}
        }
        keep_chunk_max
    }
}
