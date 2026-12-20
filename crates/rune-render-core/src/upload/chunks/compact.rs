//! Compact `24 B` glyph sub-allocation, packing scratch, and residency helpers for [`super::ChunkArena`].
//!
//! Each compacted chunk keeps its non-compacted instances packed contiguously inside
//! `ChunkArena::buffer` (`128 B` each) and stores its eligible glyph runs inside the renderer's
//! shared [`crate::draw::compact_glyph::CompactGlyphGpu`] vertex (`24 B` each) and dynamic style
//! uniform (`4 KiB`-aligned block) buffers. A chunk is compacted only when its saved vertex bytes
//! (`glyph_len × 104 B`) strictly exceed its aligned style-block footprint
//! (`style_blocks × style_block_stride`), so small chrome chunks never increase VRAM.

#![forbid(unsafe_code)]

use std::mem::size_of;
use std::ops::Range;

use super::{ChunkArena, DrawChunkRef};

use crate::draw::classify::{COMPACT_MAX_STYLES, GLYPH_PACK_SAVED_BYTES_PER_GLYPH};
use crate::draw::compact_glyph::{
    COMPACT_STYLE_BLOCK_BYTES, CompactGlyphInstance, CompactGlyphPlan, CompactGlyphRun,
    CompactGlyphStyle, has_compact_glyph_candidate, has_compact_lcd_candidate,
};
use crate::{Instance, MAX_SPATIAL_NODES};

/// Minimum logical instances a chunk needs before compact packing can strictly save VRAM against
/// one `4 KiB` style uniform block (`40 × 104 B = 4,160 B > 4,096 B`).
pub(crate) const MIN_CHUNK_COMPACT_GLYPHS: usize =
    (COMPACT_STYLE_BLOCK_BYTES / GLYPH_PACK_SAVED_BYTES_PER_GLYPH) as usize + 1;
/// Minimum compact glyph pool capacity (`8,192 × 24 B = 192 KiB`) before fragmentation compaction.
pub(crate) const COMPACT_GLYPH_MIN_COMPACT_CAP: u32 = 8_192;
/// Minimum compact style-block pool capacity (`64 × 4 KiB = 256 KiB`) before fragmentation compaction.
pub(crate) const COMPACT_STYLE_MIN_COMPACT_CAP: u32 = 64;
/// Sentinel indicating a compact glyph run mixes more than one normalized `SpatialNode` slot.
#[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
pub(crate) const MIXED_SPATIAL_ID: u16 = u16::MAX;

/// Chunk contains `>= MIN_CHUNK_COMPACT_GLYPHS` instances and at least one compact glyph candidate.
pub(crate) const COMPACT_FLAG_HAS_CANDIDATE: u8 = 1 << 0;
/// Chunk contains `>= MIN_CHUNK_COMPACT_GLYPHS` instances and at least one compact LCD candidate.
pub(crate) const COMPACT_FLAG_HAS_LCD_CANDIDATE: u8 = 1 << 1;
/// Chunk was already evaluated while compact glyph pipelines were ready (prevents repeat misses).
pub(crate) const COMPACT_FLAG_PACKED_READY: u8 = 1 << 2;
/// Chunk was already evaluated with LCD compact packing enabled.
pub(crate) const COMPACT_FLAG_PACKED_LCD: u8 = 1 << 3;

const _: () = {
    assert!(MIN_CHUNK_COMPACT_GLYPHS == 40);
    assert!((MIXED_SPATIAL_ID as usize) >= MAX_SPATIAL_NODES);
    assert!(COMPACT_MAX_STYLES == 64);
};

/// Returns the aligned dynamic uniform byte stride for one `4 KiB` compact style block.
#[cfg_attr(not(test), allow(dead_code))]
#[inline]
pub(crate) fn aligned_style_block_stride(min_uniform_align: u32) -> u64 {
    let align = u64::from(min_uniform_align).max(4);
    COMPACT_STYLE_BLOCK_BYTES.next_multiple_of(align)
}

/// Returns `true` when packing `glyph_len` glyphs into `style_blocks` aligned blocks strictly saves
/// GPU buffer bytes compared with `glyph_len` wide `128 B` instances.
#[inline]
pub(crate) fn compact_saves_vram(
    glyph_len: u32,
    style_blocks: u32,
    style_block_stride: u64,
) -> bool {
    if glyph_len == 0 || style_blocks == 0 || style_block_stride == 0 {
        return false;
    }
    let saved_vertex = u64::from(glyph_len).saturating_mul(GLYPH_PACK_SAVED_BYTES_PER_GLYPH);
    let style_bytes = u64::from(style_blocks).saturating_mul(style_block_stride);
    saved_vertex > style_bytes
}

/// Returns `true` when `style_offset + style_blocks` dynamic uniform offsets all fit inside `u32`.
#[inline]
pub(crate) fn style_range_fits_u32_offset(
    style_offset: u32,
    style_blocks: u32,
    style_block_stride: u64,
) -> bool {
    let Some(end_block) = style_offset.checked_add(style_blocks) else {
        return false;
    };
    u64::from(end_block)
        .checked_mul(style_block_stride)
        .is_some_and(|bytes| u32::try_from(bytes).is_ok())
}

/// Normalizes a raw `SpatialNode` slot id to match WGSL `select(0u, raw_sid, raw_sid < 256u)`.
#[inline]
const fn normalize_spatial_id(raw: u16) -> u16 {
    if (raw as usize) < MAX_SPATIAL_NODES {
        raw
    } else {
        0
    }
}

/// Returns the shared normalized `SpatialNode` slot for `glyphs`, or [`MIXED_SPATIAL_ID`] if the
/// run mixes multiple slots.
#[inline]
pub(crate) fn uniform_run_spatial_id(glyphs: &[CompactGlyphInstance]) -> u16 {
    let Some(first) = glyphs.first() else {
        return 0;
    };
    let sid = normalize_spatial_id((first.style_index >> 8) as u16);
    if glyphs[1..]
        .iter()
        .all(|g| normalize_spatial_id((g.style_index >> 8) as u16) == sid)
    {
        sid
    } else {
        MIXED_SPATIAL_ID
    }
}

/// Best-fit coalescing 1D range allocator with tail trimming.
#[derive(Clone, Debug, Default)]
pub(crate) struct RangePool {
    pub(crate) free: Vec<(u32, u32)>,
    pub(crate) free_len: u32,
    pub(crate) total_cap: u32,
}

impl RangePool {
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.free.clear();
        self.free_len = 0;
        self.total_cap = 0;
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.total_cap == 0
    }

    /// Allocates a best-fit slice of `cap` units from the free list or bumps `total_cap`.
    pub(crate) fn alloc(&mut self, cap: u32) -> Option<u32> {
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
            self.free_len = self.free_len.saturating_sub(cap);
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
    /// when the coalesced span reaches the end of the pool.
    pub(crate) fn free(&mut self, offset: u32, cap: u32) {
        if cap == 0 {
            return;
        }
        let mut start = offset;
        let mut len = cap;
        self.free_len = self.free_len.saturating_add(cap);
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
            self.free_len = self.free_len.saturating_sub(len);
        } else {
            self.free.insert(idx, (start, len));
        }
    }

    #[inline]
    pub(crate) fn should_compact(&self, outstanding_encoders: usize, min_cap: u32) -> bool {
        outstanding_encoders == 0
            && self.total_cap > min_cap
            && self.free_len.saturating_mul(2) > self.total_cap
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.free.capacity().saturating_mul(size_of::<(u32, u32)>())
    }
}

/// Persistent compact-glyph slice metadata owned by one [`super::ChunkSlot`].
///
/// `runs` stay chunk-relative (`compact_start` in `0..glyph_len`, `style_block` in
/// `0..style_blocks`); `draw::chunks` adds `glyph_offset` and `style_offset` when issuing draws.
/// CPU glyph/style payloads are never retained after upload.
#[derive(Clone, Debug)]
pub(crate) struct ChunkCompactSlot {
    #[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
    pub(crate) glyph_offset: u32,
    pub(crate) glyph_len: u32,
    pub(crate) glyph_cap: u32,
    #[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
    pub(crate) style_offset: u32,
    pub(crate) style_blocks: u32,
    pub(crate) has_lcd: bool,
    pub(crate) runs: Vec<CompactGlyphRun>,
    pub(crate) run_spatial_ids: Vec<u16>,
}

impl ChunkCompactSlot {
    #[inline]
    pub(crate) fn new(
        glyph_offset: u32,
        glyph_len: u32,
        glyph_cap: u32,
        style_offset: u32,
        style_blocks: u32,
        has_lcd: bool,
    ) -> Self {
        Self {
            glyph_offset,
            glyph_len,
            glyph_cap,
            style_offset,
            style_blocks,
            has_lcd,
            runs: Vec::new(),
            run_spatial_ids: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn reset_range(
        &mut self,
        glyph_offset: u32,
        glyph_len: u32,
        glyph_cap: u32,
        style_offset: u32,
        style_blocks: u32,
        has_lcd: bool,
    ) {
        self.glyph_offset = glyph_offset;
        self.glyph_len = glyph_len;
        self.glyph_cap = glyph_cap;
        self.style_offset = style_offset;
        self.style_blocks = style_blocks;
        self.has_lcd = has_lcd;
        self.runs.clear();
        self.run_spatial_ids.clear();
    }

    #[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn run_spatial_id(&self, idx: usize) -> u16 {
        self.run_spatial_ids
            .get(idx)
            .copied()
            .unwrap_or(MIXED_SPATIAL_ID)
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.runs
            .capacity()
            .saturating_mul(size_of::<CompactGlyphRun>())
            + self
                .run_spatial_ids
                .capacity()
                .saturating_mul(size_of::<u16>())
    }
}

/// Packed payload slice inside [`PendingCompactScratch`] for one dirty chunk during `prepare_chunks`.
#[derive(Clone, Debug)]
pub(crate) struct PendingCompactEntry {
    pub(crate) runs: Range<usize>,
    pub(crate) glyphs: Range<usize>,
    pub(crate) styles: Range<usize>,
    pub(crate) style_blocks: u32,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) has_lcd: bool,
}

/// Reusable flat staging scratch holding packed compact payloads for dirty chunks within one
/// `prepare_chunks` call. Cleared immediately after upload and released on idle eviction.
#[derive(Clone, Debug, Default)]
pub(crate) struct PendingCompactScratch {
    pub(crate) entries: Vec<PendingCompactEntry>,
    pub(crate) runs: Vec<CompactGlyphRun>,
    pub(crate) run_spatial_ids: Vec<u16>,
    pub(crate) glyphs: Vec<CompactGlyphInstance>,
    pub(crate) styles: Vec<CompactGlyphStyle>,
}

impl PendingCompactScratch {
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.runs.clear();
        self.run_spatial_ids.clear();
        self.glyphs.clear();
        self.styles.clear();
    }

    /// Shrinks oversized scratch capacity after a large dirty burst while keeping modest headroom.
    pub(crate) fn clear_and_trim(&mut self) {
        self.clear();
        if self.entries.capacity() > 32 {
            self.entries.shrink_to(16);
        }
        if self.runs.capacity() > 64 {
            self.runs.shrink_to(32);
        }
        if self.run_spatial_ids.capacity() > 64 {
            self.run_spatial_ids.shrink_to(32);
        }
        if self.glyphs.capacity() > 1_024 {
            self.glyphs.shrink_to(256);
        }
        if self.styles.capacity() > COMPACT_MAX_STYLES * 4 {
            self.styles.shrink_to(COMPACT_MAX_STYLES);
        }
    }

    #[inline]
    pub(crate) fn release_for_idle(&mut self) {
        *self = Self::default();
    }

    /// Packs `instances` via `plan` and appends the packed payload when it strictly saves VRAM.
    /// Returns `(Some((entry_idx, glyph_len, style_blocks, has_lcd)), flags)` on acceptance, or
    /// `(None, flags)` when the chunk should stay wide.
    pub(crate) fn try_pack_chunk(
        &mut self,
        plan: &mut CompactGlyphPlan,
        instances: &[Instance],
        allow_lcd: bool,
        style_block_stride: u64,
    ) -> (Option<(u32, u32, u32, bool)>, u8) {
        let base_flags =
            COMPACT_FLAG_PACKED_READY | if allow_lcd { COMPACT_FLAG_PACKED_LCD } else { 0 };
        if instances.len() < MIN_CHUNK_COMPACT_GLYPHS || !has_compact_glyph_candidate(instances) {
            return (None, base_flags);
        }
        let has_lcd_cand = has_compact_lcd_candidate(instances);
        plan.pack_with_lcd(instances, allow_lcd);
        let glyph_len = plan.glyphs.len() as u32;
        let style_blocks = plan.style_blocks;
        if plan.is_empty()
            || !compact_saves_vram(glyph_len, style_blocks, style_block_stride)
            || !style_range_fits_u32_offset(0, style_blocks, style_block_stride)
        {
            plan.clear();
            let retry_lcd = if has_lcd_cand && !allow_lcd {
                COMPACT_FLAG_HAS_CANDIDATE | COMPACT_FLAG_HAS_LCD_CANDIDATE
            } else {
                0
            };
            return (None, base_flags | retry_lcd);
        }
        let has_lcd = plan.has_lcd_runs();
        let entry_idx = self.entries.len() as u32;
        let run_start = self.runs.len();
        self.runs.extend_from_slice(&plan.runs);
        self.run_spatial_ids.reserve(plan.runs.len());
        for r in &plan.runs {
            let gs = r.compact_start as usize;
            let ge = gs + (r.len() as usize);
            self.run_spatial_ids
                .push(uniform_run_spatial_id(&plan.glyphs[gs..ge]));
        }
        let glyph_start = self.glyphs.len();
        self.glyphs.extend_from_slice(&plan.glyphs);
        let style_start = self.styles.len();
        self.styles.extend_from_slice(&plan.styles);
        self.entries.push(PendingCompactEntry {
            runs: run_start..self.runs.len(),
            glyphs: glyph_start..self.glyphs.len(),
            styles: style_start..self.styles.len(),
            style_blocks,
            has_lcd,
        });
        plan.clear();
        let flags = base_flags
            | COMPACT_FLAG_HAS_CANDIDATE
            | if has_lcd_cand {
                COMPACT_FLAG_HAS_LCD_CANDIDATE
            } else {
                0
            };
        (Some((entry_idx, glyph_len, style_blocks, has_lcd)), flags)
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.entries
            .capacity()
            .saturating_mul(size_of::<PendingCompactEntry>())
            + self
                .runs
                .capacity()
                .saturating_mul(size_of::<CompactGlyphRun>())
            + self
                .run_spatial_ids
                .capacity()
                .saturating_mul(size_of::<u16>())
            + self
                .glyphs
                .capacity()
                .saturating_mul(size_of::<CompactGlyphInstance>())
            + self
                .styles
                .capacity()
                .saturating_mul(size_of::<CompactGlyphStyle>())
    }
}

/// Computes unready candidate flags (`HAS_CANDIDATE` / `HAS_LCD_CANDIDATE`) for a chunk uploaded
/// wide while compact glyph pipelines are unavailable or compiling.
#[inline]
pub(crate) fn scan_unready_candidate_flags(instances: &[Instance]) -> u8 {
    if instances.len() < MIN_CHUNK_COMPACT_GLYPHS || !has_compact_glyph_candidate(instances) {
        return 0;
    }
    if has_compact_lcd_candidate(instances) {
        COMPACT_FLAG_HAS_CANDIDATE | COMPACT_FLAG_HAS_LCD_CANDIDATE
    } else {
        COMPACT_FLAG_HAS_CANDIDATE
    }
}

/// Lazily boxed compact-glyph range allocator owned by [`super::ChunkArena`].
#[derive(Debug, Default)]
pub(crate) struct ChunkCompactArena {
    pub(crate) glyphs: RangePool,
    pub(crate) styles: RangePool,
    pub(crate) gpu_generation: u64,
    pub(crate) pending: PendingCompactScratch,
}

impl ChunkCompactArena {
    #[inline]
    pub(crate) fn new(gpu_generation: u64) -> Self {
        Self {
            glyphs: RangePool::default(),
            styles: RangePool::default(),
            gpu_generation,
            pending: PendingCompactScratch::default(),
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.glyphs.is_empty() && self.styles.is_empty()
    }

    #[inline]
    pub(crate) fn free_slot(&mut self, slot: &ChunkCompactSlot) {
        self.glyphs.free(slot.glyph_offset, slot.glyph_cap);
        self.styles.free(slot.style_offset, slot.style_blocks);
    }

    #[inline]
    pub(crate) fn reset_pools(&mut self, gpu_generation: u64) {
        self.glyphs.clear();
        self.styles.clear();
        self.gpu_generation = gpu_generation;
    }

    #[inline]
    pub(crate) fn should_compact(&self, outstanding_encoders: usize) -> bool {
        self.glyphs
            .should_compact(outstanding_encoders, COMPACT_GLYPH_MIN_COMPACT_CAP)
            || self
                .styles
                .should_compact(outstanding_encoders, COMPACT_STYLE_MIN_COMPACT_CAP)
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.glyphs.heap_bytes() + self.styles.heap_bytes() + self.pending.heap_bytes()
    }
}

impl ChunkArena {
    pub(super) fn release_slot_compact(
        compact: &mut Option<Box<ChunkCompactArena>>,
        slot_compact: Option<Box<ChunkCompactSlot>>,
    ) {
        let Some(cslot) = slot_compact else {
            return;
        };
        if let Some(ca) = compact.as_deref_mut() {
            ca.free_slot(&cslot);
            if ca.is_empty() && ca.pending.heap_bytes() == 0 {
                *compact = None;
            }
        }
    }

    #[inline]
    pub(super) fn take_pending(&mut self) -> PendingCompactScratch {
        self.compact
            .as_deref_mut()
            .map_or_default(|ca| std::mem::take(&mut ca.pending))
    }

    #[inline]
    pub(super) fn put_pending(&mut self, mut pending: PendingCompactScratch) {
        if let Some(ca) = self.compact.as_deref_mut() {
            if ca.is_empty() {
                self.compact = None;
            } else {
                pending.clear_and_trim();
                ca.pending = pending;
            }
        }
    }

    /// Drops compact sub-allocations after compact GPU buffers changed, were overwritten by flat
    /// mode, or became unavailable. Wide-only slots keep their cached `epoch`.
    pub(crate) fn invalidate_compact_slots(&mut self, next_gpu_gen: u64) {
        if self.compact.is_none() {
            return;
        }
        for s in self.slots.values_mut() {
            if s.compact.take().is_some() {
                s.epoch = 0;
            }
        }
        if next_gpu_gen == 0 {
            self.compact = None;
        } else if let Some(ca) = self.compact.as_deref_mut() {
            ca.reset_pools(next_gpu_gen);
        }
    }

    /// Like [`Self::is_hit`], also requiring the slot's compact-glyph packing state to match
    /// `(compact_ready, allow_lcd)` without thrashing on chunks that do not benefit from packing.
    #[inline]
    pub(crate) fn is_hit_for_compact(
        &self,
        chunk: &DrawChunkRef<'_>,
        compact_ready: bool,
        allow_lcd: bool,
    ) -> bool {
        let Some(s) = self.slots.get(&chunk.chunk_id) else {
            return false;
        };
        if s.epoch != self.global_chunk_epoch
            || s.revision != chunk.revision
            || s.len as usize != chunk.instances.len()
        {
            return false;
        }
        let lcd_pending = allow_lcd
            && (s.compact_flags & COMPACT_FLAG_HAS_LCD_CANDIDATE) != 0
            && (s.compact_flags & COMPACT_FLAG_PACKED_LCD) == 0;
        if s.compact.is_some() {
            compact_ready && (allow_lcd || !s.has_compact_lcd()) && !lcd_pending
        } else if !compact_ready {
            true
        } else {
            let gray_pending = (s.compact_flags & COMPACT_FLAG_HAS_CANDIDATE) != 0
                && (s.compact_flags & COMPACT_FLAG_PACKED_READY) == 0;
            !gray_pending && !lcd_pending
        }
    }
}

#[cfg(test)]
#[path = "compact_tests.rs"]
mod tests;
