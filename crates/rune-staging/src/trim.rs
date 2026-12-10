//! Residency snapshots and active/idle staging chunk trimming.

use std::sync::atomic::Ordering;

use crate::{IDLE_KEEP_BYTES, IDLE_KEEP_CHUNKS, Staging, oversized, ring};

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
        self.with_locked(|s, atomics, retired| {
            if matches!(
                ring::step(&mut s.normal, ring::Event::TrimAll),
                Some(ring::Effect::InvalidateBurstReturns)
            ) {
                atomics.invalidate_normal_burst();
            }
            s.step_oversized_no_receive(atomics, oversized::Event::Trim, retired);
            while let Ok(chunk) = s.returned.try_recv() {
                atomics.counters.returned_bytes.fetch_sub(chunk.buffer.size(), Ordering::Relaxed);
                atomics.counters.returned_chunks.fetch_sub(1, Ordering::Relaxed);
                retired.push(chunk);
            }
            retired.append(&mut s.free);
        });
    }

    /// Frees retained oversized (> `KEEP_CHUNK_MAX`) chunks, resets the oversized pool, transitions
    /// the normal ring to `SmallActive`, invalidates in-flight burst (> `SMALL_ACTIVE_CHUNK_MAX`)
    /// returns so they drop on completion, and trims idle normal chunks down to
    /// `IDLE_KEEP_CHUNKS` / `IDLE_KEEP_BYTES` (1 chunk, 128 KiB total), keeping one small chunk
    /// warm so the next typical frame allocates nothing while releasing larger burst chunks.
    pub fn trim_oversized(&self) {
        self.with_locked(|s, atomics, retired| {
            if matches!(
                ring::step(&mut s.normal, ring::Event::SoftTrim),
                Some(ring::Effect::InvalidateBurstReturns)
            ) {
                atomics.invalidate_normal_burst();
            }
            s.step_oversized_no_receive(atomics, oversized::Event::Trim, retired);
            while let Ok(mut chunk) = s.returned.try_recv() {
                atomics.counters.returned_bytes.fetch_sub(chunk.buffer.size(), Ordering::Relaxed);
                atomics.counters.returned_chunks.fetch_sub(1, Ordering::Relaxed);
                if chunk.buffer.size() <= IDLE_KEEP_BYTES {
                    chunk.used = 0;
                    s.free.push(chunk);
                } else {
                    retired.push(chunk);
                }
            }
            ring::trim_free(&mut s.free, IDLE_KEEP_CHUNKS, IDLE_KEEP_BYTES, retired);
        });
    }
}
