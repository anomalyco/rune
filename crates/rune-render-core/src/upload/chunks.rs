//! Persistent per-chunk GPU vertex-buffer arena (`ChunkArena`) and [`DrawChunkRef`].
//!
//! Lazily boxed inside [`super::Uploads`] (`0 B` heap and `0 B` VRAM when unused or when
//! `RUNE_SPATIAL_NODES=0`). Each eligible content-local draw chunk keeps a persistent bucketed
//! slice inside a dedicated [`GrowBuffer`] along with cached per-chunk [`RunKind`] and
//! [`BatchBind`] tables. On a pure-scroll frame where every chunk's `(revision, len, epoch)`
//! matches, `Renderer::prepare_chunks` skips instance hashing, reclassification, batching, and
//! staging writes (`0 B` of `Instance` data uploaded) and updates only the changed `48 B`
//! `SpatialNode` slots.

#![forbid(unsafe_code)]

use std::mem::size_of;
use std::ops::Range;

use rune_core::fx::FxHashMap;
use rune_staging::GrowBuffer;

use crate::{BatchBind, Instance, RunKind};

mod prepare;

/// Minimum per-chunk slice capacity in instances (`16 × 128 B = 2 KiB`).
pub const MIN_CHUNK_CAP: u32 = 16;
/// Upper bound (in instances) for power-of-two capacity bucketing before `+25%` / `512`-aligned
/// growth.
pub const POW2_BUCKET_MAX: u32 = 1_024;
/// Alignment quantum (in instances) above [`POW2_BUCKET_MAX`].
pub const LARGE_BUCKET_ALIGN: u32 = 512;
/// Initial GPU [`GrowBuffer`] capacity in instances (`256 × 128 B = 32 KiB`).
pub const INITIAL_CHUNK_CAP: usize = 256;
/// Frames an unreferenced chunk survives before eviction under normal capacity.
pub const STALE_EVICT_FRAMES: u64 = 60;
/// Frames an unreferenced chunk survives before eviction once `total_cap` exceeds
/// [`EVICT_BUDGET_CAP`].
pub const BUDGET_EVICT_FRAMES: u64 = 4;
/// Minimum `total_cap` (`8,192 × 128 B = 1 MiB`) required before fragment compaction triggers.
pub const COMPACT_MIN_CAP: u32 = 8_192;
/// Soft `total_cap` budget (`65,536 × 128 B = 8 MiB`) that tightens stale-chunk eviction.
pub const EVICT_BUDGET_CAP: u32 = 65_536;

/// Borrowed input slice for one content-local draw chunk submitted to
/// [`crate::Renderer::prepare_chunks`].
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct DrawChunkRef<'a> {
    pub chunk_id: u64,
    pub revision: u64,
    pub spatial_id: u16,
    pub instances: &'a [Instance],
}

/// Persistent GPU slice and cached draw-batch metadata owned by one chunk in [`ChunkArena`].
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ChunkSlot {
    pub offset: u32,
    pub len: u32,
    pub cap: u32,
    pub revision: u64,
    pub last_used_frame: u64,
    pub(crate) epoch: u64,
    pub(crate) kinds: Vec<RunKind>,
    pub(crate) batches: Vec<(Range<u32>, BatchBind)>,
}

/// Ordered active chunk drawn by `Renderer::draw_chunks_inner` for the current frame.
#[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActiveChunk {
    pub(crate) chunk_id: u64,
    pub(crate) offset: u32,
    pub(crate) len: u32,
    pub(crate) logical_start: u32,
}

/// Cumulative upload telemetry recorded by [`ChunkArena`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct ChunkArenaStats {
    pub chunk_hits: u64,
    pub chunk_misses: u64,
    pub chunk_bytes_uploaded: u64,
    pub spatial_bytes_uploaded: u64,
}

/// Rounds a chunk's instance count up to its bucketed slice capacity (`>= 16`, power-of-two up to
/// `1024`, then `+25%` rounded up to a `512`-instance multiple).
#[inline]
#[doc(hidden)]
pub const fn bucket_capacity(len: u32) -> u32 {
    if len == 0 {
        return 0;
    }
    if len <= MIN_CHUNK_CAP {
        return MIN_CHUNK_CAP;
    }
    if len <= POW2_BUCKET_MAX {
        return len.next_power_of_two();
    }
    let grown = len.saturating_add(len >> 2);
    match grown.checked_next_multiple_of(LARGE_BUCKET_ALIGN) {
        Some(v) => v,
        None => u32::MAX,
    }
}

/// Persistent GPU slice allocator and active draw list for [`crate::Renderer::prepare_chunks`].
#[doc(hidden)]
pub struct ChunkArena {
    pub(crate) buffer: Option<GrowBuffer>,
    pub(crate) slots: FxHashMap<u64, ChunkSlot>,
    free: Vec<(u32, u32)>,
    free_instances: u32,
    total_cap: u32,
    global_chunk_epoch: u64,
    last_atlas_resets: u64,
    frame: u64,
    active: bool,
    pub(crate) active_chunks: Vec<ActiveChunk>,
    pub(crate) held_paint: Option<(u64, usize)>,
    pub chunk_hits: u64,
    pub chunk_misses: u64,
    pub chunk_bytes_uploaded: u64,
    pub spatial_bytes_uploaded: u64,
}

impl Default for ChunkArena {
    fn default() -> Self {
        Self::new(0)
    }
}

impl ChunkArena {
    /// Creates an empty arena holding zero heap or GPU allocations.
    #[inline]
    pub fn new(atlas_resets: u64) -> Self {
        Self {
            buffer: None,
            slots: FxHashMap::default(),
            free: Vec::new(),
            free_instances: 0,
            total_cap: 0,
            global_chunk_epoch: 1,
            last_atlas_resets: atlas_resets,
            frame: 0,
            active: false,
            active_chunks: Vec::new(),
            held_paint: None,
            chunk_hits: 0,
            chunk_misses: 0,
            chunk_bytes_uploaded: 0,
            spatial_bytes_uploaded: 0,
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active && self.buffer.is_some()
    }
    #[inline]
    pub(crate) fn matches_ui_baseline(&self, paint: u64, len: usize) -> bool {
        self.held_paint == Some((paint, len))
    }
    #[inline]
    pub(crate) fn deactivate(&mut self) {
        self.active = false;
        self.active_chunks.clear();
        self.held_paint = None;
    }
    #[inline]
    pub fn epoch(&self) -> u64 {
        self.global_chunk_epoch
    }
    #[inline]
    pub fn frame(&self) -> u64 {
        self.frame
    }
    #[inline]
    pub fn total_cap(&self) -> u32 {
        self.total_cap
    }
    #[inline]
    pub fn free_instances(&self) -> u32 {
        self.free_instances
    }
    #[inline]
    pub fn free_list(&self) -> &[(u32, u32)] {
        &self.free
    }
    #[inline]
    pub fn slot(&self, chunk_id: u64) -> Option<&ChunkSlot> {
        self.slots.get(&chunk_id)
    }
    #[inline]
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn stats(&self) -> ChunkArenaStats {
        ChunkArenaStats {
            chunk_hits: self.chunk_hits,
            chunk_misses: self.chunk_misses,
            chunk_bytes_uploaded: self.chunk_bytes_uploaded,
            spatial_bytes_uploaded: self.spatial_bytes_uploaded,
        }
    }

    #[inline]
    pub fn reset_stats(&mut self) {
        self.chunk_hits = 0;
        self.chunk_misses = 0;
        self.chunk_bytes_uploaded = 0;
        self.spatial_bytes_uploaded = 0;
    }

    #[inline]
    pub fn advance_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1).max(1);
    }

    /// Bumps the global chunk epoch so every cached slot re-uploads on next use without dropping
    /// the currently drawn buffer before the next `prepare_chunks`.
    #[inline]
    pub fn invalidate(&mut self) {
        self.global_chunk_epoch = self.global_chunk_epoch.wrapping_add(1).max(1);
        self.held_paint = None;
    }

    /// Invalidates all cached slots whenever `atlas.resets()` changed.
    #[inline]
    pub fn sync_atlas_resets(&mut self, atlas_resets: u64) -> bool {
        if self.last_atlas_resets != atlas_resets {
            self.last_atlas_resets = atlas_resets;
            self.invalidate();
            true
        } else {
            false
        }
    }

    /// Clears all logical slot assignments and bumps the epoch ahead of a full repack or buffer
    /// recreation.
    pub fn reset_slots(&mut self) {
        self.slots.clear();
        self.free.clear();
        self.free_instances = 0;
        self.total_cap = 0;
        self.invalidate();
    }

    #[inline]
    pub fn is_hit(&self, chunk: &DrawChunkRef<'_>) -> bool {
        self.slots.get(&chunk.chunk_id).is_some_and(|s| {
            s.epoch == self.global_chunk_epoch
                && s.revision == chunk.revision
                && s.len as usize == chunk.instances.len()
        })
    }

    #[inline]
    pub(crate) fn has_nonempty_slot(&self, chunk_id: u64) -> bool {
        self.slots.get(&chunk_id).is_some_and(|s| s.cap > 0)
    }

    /// Allocates a best-fit slice of `cap` instances from the free list or bumps `total_cap`.
    pub fn alloc_range(&mut self, cap: u32) -> Option<u32> {
        if cap == 0 {
            return Some(0);
        }
        let mut best: Option<(usize, u32)> = None;
        for (idx, &(_, c)) in self.free.iter().enumerate() {
            if c >= cap && best.is_none_or(|(_, bc)| c < bc) {
                best = Some((idx, c));
                if c == cap {
                    break;
                }
            }
        }
        if let Some((idx, c)) = best {
            let o = self.free[idx].0;
            self.free_instances = self.free_instances.saturating_sub(cap);
            if c == cap {
                self.free.remove(idx);
            } else {
                self.free[idx] = (o.saturating_add(cap), c - cap);
            }
            Some(o)
        } else {
            let o = self.total_cap;
            self.total_cap = o.checked_add(cap)?;
            Some(o)
        }
    }

    /// Returns `[offset .. offset + cap)` to the sorted coalescing free list, trimming `total_cap`
    /// when the coalesced span reaches the end of the arena.
    pub fn free_range(&mut self, offset: u32, cap: u32) {
        if cap == 0 {
            return;
        }
        let mut start = offset;
        let mut len = cap;
        self.free_instances = self.free_instances.saturating_add(cap);
        let mut idx = self.free.partition_point(|&(o, _)| o < start);
        if idx > 0 {
            let (po, pc) = self.free[idx - 1];
            if po.saturating_add(pc) == start {
                start = po;
                len = len.saturating_add(pc);
                self.free.remove(idx - 1);
                idx -= 1;
            }
        }
        if idx < self.free.len() {
            let (no, nc) = self.free[idx];
            if start.saturating_add(len) == no {
                len = len.saturating_add(nc);
                self.free.remove(idx);
            }
        }
        if start.saturating_add(len) == self.total_cap {
            self.total_cap = start;
            self.free_instances = self.free_instances.saturating_sub(len);
        } else {
            self.free.insert(idx, (start, len));
        }
    }

    /// Inserts or updates a logical slot for `chunk_id`, returning `Some((offset, needs_upload))`.
    pub fn place_chunk(&mut self, chunk_id: u64, len: u32, revision: u64) -> Option<(u32, bool)> {
        if len == 0 {
            if let Some(old) = self.slots.remove(&chunk_id) {
                self.free_range(old.offset, old.cap);
            }
            return Some((0, false));
        }
        let (frame, epoch) = (self.frame, self.global_chunk_epoch);
        if let Some(slot) = self.slots.get_mut(&chunk_id) {
            if slot.epoch == epoch && slot.revision == revision && slot.len == len {
                slot.last_used_frame = frame;
                return Some((slot.offset, false));
            }
            if len <= slot.cap {
                (slot.len, slot.revision, slot.last_used_frame, slot.epoch) =
                    (len, revision, frame, epoch);
                return Some((slot.offset, true));
            }
        }
        if let Some(old) = self.slots.remove(&chunk_id) {
            self.free_range(old.offset, old.cap);
        }
        let cap = bucket_capacity(len);
        let offset = self.alloc_range(cap)?;
        self.slots.insert(
            chunk_id,
            ChunkSlot {
                offset,
                len,
                cap,
                revision,
                last_used_frame: frame,
                epoch,
                kinds: Vec::new(),
                batches: Vec::new(),
            },
        );
        Some((offset, true))
    }

    /// Evicts chunks unused past [`STALE_EVICT_FRAMES`] (or [`BUDGET_EVICT_FRAMES`] above
    /// [`EVICT_BUDGET_CAP`]). Never evicts slots used on the current frame.
    pub fn evict_stale(&mut self) -> usize {
        let stale_age = if self.total_cap > EVICT_BUDGET_CAP {
            BUDGET_EVICT_FRAMES
        } else {
            STALE_EVICT_FRAMES
        };
        let frame = self.frame;
        let mut freed: Vec<(u32, u32)> = Vec::new();
        self.slots.retain(|_, s| {
            let stale =
                s.last_used_frame < frame && s.last_used_frame.saturating_add(stale_age) < frame;
            if stale {
                freed.push((s.offset, s.cap));
            }
            !stale
        });
        let count = freed.len();
        for (o, c) in freed {
            self.free_range(o, c);
        }
        count
    }

    /// Drops slots not referenced on the latest active frame during visible idle rest.
    pub(crate) fn evict_unused_for_idle(&mut self) {
        let frame = self.frame;
        let mut freed: Vec<(u32, u32)> = Vec::new();
        self.slots.retain(|_, s| {
            let keep = s.last_used_frame == frame;
            if !keep {
                freed.push((s.offset, s.cap));
            }
            keep
        });
        for (o, c) in freed {
            self.free_range(o, c);
        }
        self.active_chunks.shrink_to_fit();
    }

    /// Returns `true` when fragmentation exceeds 50% above `1 MiB` and no drawn encoder is
    /// outstanding.
    #[inline]
    pub fn should_compact(&self, outstanding_encoders: usize) -> bool {
        outstanding_encoders == 0
            && self.total_cap > COMPACT_MIN_CAP
            && self.free_instances.saturating_mul(2) > self.total_cap
    }

    /// Resets logical slots and bumps the epoch when [`Self::should_compact`] holds.
    #[inline]
    pub fn compact_if_needed(&mut self, outstanding_encoders: usize) -> bool {
        if self.should_compact(outstanding_encoders) {
            self.reset_slots();
            true
        } else {
            false
        }
    }

    /// Rust-heap bytes held inside this arena's map and vectors (`0` when empty).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        let map = self
            .slots
            .capacity()
            .saturating_mul(size_of::<(u64, ChunkSlot)>());
        let nested: usize = self
            .slots
            .values()
            .map(|s| {
                s.kinds.capacity().saturating_mul(size_of::<RunKind>())
                    + s.batches
                        .capacity()
                        .saturating_mul(size_of::<(Range<u32>, BatchBind)>())
            })
            .sum();
        map + nested
            + self.free.capacity().saturating_mul(size_of::<(u32, u32)>())
            + self
                .active_chunks
                .capacity()
                .saturating_mul(size_of::<ActiveChunk>())
    }

    #[inline]
    pub(crate) fn buffer_residency(&self) -> Option<(u64, u64)> {
        let buf = self.buffer.as_ref()?;
        let alloc = buf.buffer().size();
        let live: u32 = self
            .active_chunks
            .iter()
            .map(|c| c.len)
            .fold(0u32, u32::saturating_add);
        let used = u64::from(live)
            .saturating_mul(size_of::<Instance>() as u64)
            .min(alloc);
        Some((alloc, used))
    }
}
