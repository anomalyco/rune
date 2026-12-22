//! Wide and compact slot-layout staging, repacking, and non-compacted slice upload helpers for
//! [`super::ChunkArena`].

#![forbid(unsafe_code)]

use std::mem::size_of;

use rune_staging::GrowBuffer;

use super::compact::{
    COMPACT_FLAG_HAS_CANDIDATE, COMPACT_FLAG_HAS_LCD_CANDIDATE, ChunkCompactArena,
    ChunkCompactSlot, MIN_CHUNK_COMPACT_GLYPHS, PendingCompactScratch, style_range_fits_u32_offset,
};
use super::{
    CHUNK_BOUNDS_BLOCK, ChunkArena, ChunkSlot, DrawChunkRef, INITIAL_CHUNK_CAP, LocalBounds,
    MIN_CHUNK_CAP, bucket_capacity,
};
use crate::draw::compact_glyph::chunks::ChunkCompactMode;
use crate::draw::compact_glyph::{
    CompactGlyphGpu, CompactGlyphPlan, CompactGlyphRun, has_compact_glyph_candidate,
    has_compact_lcd_candidate,
};
use crate::upload::image_fast;
use crate::Instance;

/// Returns `true` when `existing_cap` is enough larger than `bucket_capacity(wide_len)` (`wide_len > 0`)
/// that releasing and re-allocating a right-sized wide slice reclaims VRAM without oscillating at
/// bucket boundaries: either a `>= 4x` bucket drop, or at least one full bucket drop (`>= 2x`) with
/// `>= 64` freed slots and `>= 12.5%` headroom inside `target_cap`.
#[inline]
pub(crate) fn should_rebucket_wide_shrink(wide_len: u32, existing_cap: u32) -> bool {
    if wide_len == 0 || existing_cap <= MIN_CHUNK_CAP {
        return false;
    }
    let target_cap = bucket_capacity(wide_len);
    if target_cap >= existing_cap {
        return false;
    }
    if target_cap.saturating_mul(4) <= existing_cap {
        return true;
    }
    target_cap.saturating_mul(2) <= existing_cap
        && existing_cap.saturating_sub(wide_len) >= 64
        && wide_len.saturating_mul(8) <= target_cap.saturating_mul(7)
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ChunkDemand {
    pub(super) wide_len: u32,
    pub(super) glyph_len: u32,
    pub(super) style_blocks: u32,
    pub(super) compact_flags: u8,
    pub(super) has_lcd: bool,
    pub(super) pending_idx: Option<u32>,
    pub(super) is_hit: bool,
}

pub(super) fn scan_chunk_candidates(
    arena: Option<&ChunkArena>,
    atlas_resets_now: u64,
    chunks: &[DrawChunkRef<'_>],
    want_lcd: bool,
) -> (bool, bool) {
    let mut any_cand = false;
    let mut any_lcd = false;
    let valid_arena = arena.filter(|a| a.last_atlas_resets == atlas_resets_now);
    for c in chunks {
        if c.instances.is_empty() {
            continue;
        }
        let hit_flags = valid_arena.and_then(|a| a.hit_slot(c)).map(|s| s.compact_flags);
        if let Some(flags) = hit_flags {
            any_cand |= (flags & COMPACT_FLAG_HAS_CANDIDATE) != 0;
            any_lcd |= (flags & COMPACT_FLAG_HAS_LCD_CANDIDATE) != 0;
        } else if c.instances.len() >= MIN_CHUNK_COMPACT_GLYPHS
            && has_compact_glyph_candidate(c.instances)
        {
            any_cand = true;
            if want_lcd && has_compact_lcd_candidate(c.instances) {
                any_lcd = true;
            }
        }
        if any_cand && (!want_lcd || any_lcd) {
            break;
        }
    }
    (any_cand, any_lcd)
}

pub(super) fn pack_missing_compact(
    arena: &ChunkArena,
    chunks: &[DrawChunkRef<'_>],
    demand: &mut [ChunkDemand],
    pending: &mut PendingCompactScratch,
    plan: &mut CompactGlyphPlan,
    mode: ChunkCompactMode,
    only_invalidated: bool,
) -> bool {
    let mut layout_changed = false;
    let epoch = arena.global_chunk_epoch;
    for (c, d) in chunks.iter().zip(demand.iter_mut()) {
        if c.instances.is_empty() || d.glyph_len == 0 || d.pending_idx.is_some() {
            continue;
        }
        if only_invalidated
            && arena
                .slots
                .get(&c.chunk_id)
                .is_some_and(|s| s.epoch == epoch && s.compact.is_some())
        {
            continue;
        }
        let len = c.instances.len() as u32;
        let (packed, flags) = pending.try_pack_chunk(plan, c.instances, mode.allow_lcd, mode.stride);
        d.compact_flags = flags;
        match packed {
            Some((entry_idx, glyph_len, style_blocks, has_lcd)) => {
                let new_wide = len - glyph_len;
                layout_changed |= new_wide != d.wide_len || glyph_len != d.glyph_len || style_blocks != d.style_blocks;
                d.wide_len = new_wide;
                d.glyph_len = glyph_len;
                d.style_blocks = style_blocks;
                d.has_lcd = has_lcd;
                d.pending_idx = Some(entry_idx);
            }
            None => {
                layout_changed |= len != d.wide_len || d.glyph_len != 0 || d.style_blocks != 0;
                d.wide_len = len;
                d.glyph_len = 0;
                d.style_blocks = 0;
                d.has_lcd = false;
                d.pending_idx = None;
            }
        }
    }
    layout_changed
}

pub(super) fn write_wide_excluding_runs(
    gpu_buf: &rune_gpu::Buffer,
    staging: &rune_staging::Staging,
    promoted: &mut Vec<Instance>,
    wide_offset: u32,
    instances: &[Instance],
    runs: &[CompactGlyphRun],
) -> u64 {
    let mut cursor = 0usize;
    let mut dst = wide_offset as usize;
    let mut written = 0usize;
    for r in runs {
        let rs = r.wide_start as usize;
        if rs > cursor {
            let slice = &instances[cursor..rs];
            image_fast::write_promoted(gpu_buf, staging, promoted, dst, slice);
            dst += slice.len();
            written += slice.len();
        }
        cursor = r.wide_end as usize;
    }
    if cursor < instances.len() {
        let slice = &instances[cursor..];
        image_fast::write_promoted(gpu_buf, staging, promoted, dst, slice);
        written += slice.len();
    }
    (written as u64).saturating_mul(size_of::<Instance>() as u64)
}

impl ChunkArena {
    pub(super) fn stage_wide_layout(
        &mut self,
        chunks: &[DrawChunkRef<'_>],
        demand: &[ChunkDemand],
        force_recreate: bool,
        outstanding: usize,
    ) -> (bool, bool) {
        let any_wide = demand.iter().any(|d| d.wide_len > 0);
        if any_wide && (self.buffer.is_none() || force_recreate) {
            return (true, false);
        }
        let buf_cap = self.buffer.as_ref().map_or(0, GrowBuffer::capacity);
        let compacted = self.compact_if_needed(outstanding);
        for (c, d) in chunks.iter().zip(demand) {
            let len = c.instances.len() as u32;
            if len == 0 {
                if let Some(old) = self.slots.remove(&c.chunk_id) {
                    self.wide.free(old.offset, old.cap);
                    Self::release_slot_compact(&mut self.compact, old.compact);
                }
                continue;
            }
            if d.is_hit {
                continue;
            }
            if self.slots.get(&c.chunk_id).is_some_and(|s| d.wide_len > s.cap)
                && let Some(old) = self.slots.remove(&c.chunk_id)
            {
                self.wide.free(old.offset, old.cap);
                Self::release_slot_compact(&mut self.compact, old.compact);
                continue;
            }
            let Self { slots, wide, .. } = self;
            if let Some(s) = slots.get_mut(&c.chunk_id) {
                s.epoch = 0;
                s.bounds = LocalBounds::Unbounded;
                s.block_bounds.clear();
                if (len as usize) <= CHUNK_BOUNDS_BLOCK && s.block_bounds.capacity() > 0 {
                    s.block_bounds.shrink_to_fit();
                }
                if s.cap > 0
                    && (d.wide_len == 0 || should_rebucket_wide_shrink(d.wide_len, s.cap))
                {
                    wide.free(s.offset, s.cap);
                    s.offset = 0;
                    s.cap = 0;
                }
            }
        }
        for (c, d) in chunks.iter().zip(demand) {
            let len = c.instances.len() as u32;
            if len == 0
                || self
                    .slots
                    .get(&c.chunk_id)
                    .is_some_and(|s| s.cap > 0 || d.wide_len == 0)
            {
                continue;
            }
            let cap = bucket_capacity(d.wide_len);
            let Some(offset) = self.wide.alloc(cap) else {
                return (true, compacted);
            };
            if let Some(s) = self.slots.get_mut(&c.chunk_id) {
                s.offset = offset;
                s.cap = cap;
            } else {
                self.slots
                    .insert(c.chunk_id, ChunkSlot::empty(offset, len, cap, 0, self.frame, 0));
            }
        }
        let need_repack = (self.wide.total_cap as usize) > buf_cap
            || (!compacted && self.should_compact(outstanding));
        (need_repack, compacted)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn stage_compact_layout(
        &mut self,
        chunks: &[DrawChunkRef<'_>],
        demand: &[ChunkDemand],
        cg_vb_cap: usize,
        cg_sb_cap: u32,
        stride: u64,
        gpu_gen: u64,
        compact_force: bool,
        outstanding: usize,
    ) -> (bool, bool) {
        if !demand.iter().any(|d| d.glyph_len > 0) {
            let Self { slots, compact, .. } = self;
            for (c, d) in chunks.iter().zip(demand) {
                if !c.instances.is_empty()
                    && !d.is_hit
                    && let Some(s) = slots.get_mut(&c.chunk_id)
                {
                    Self::release_slot_compact(compact, s.compact.take());
                }
            }
            return (false, false);
        }
        if compact_force {
            return (true, false);
        }
        let compacted = {
            let ca = self
                .compact
                .get_or_insert_with(|| Box::new(ChunkCompactArena::new(gpu_gen)));
            ca.gpu_generation = gpu_gen;
            if ca.should_compact(outstanding) {
                ca.reset_pools(gpu_gen);
                true
            } else {
                false
            }
        };
        if compacted {
            for s in self.slots.values_mut() {
                if s.compact.take().is_some() {
                    s.epoch = 0;
                }
            }
        }
        let epoch = self.global_chunk_epoch;
        let Self { slots, compact, .. } = self;
        let ca = compact.as_deref_mut().expect("compact arena allocated");
        for (c, d) in chunks.iter().zip(demand) {
            if c.instances.is_empty() {
                continue;
            }
            let slot = slots.get_mut(&c.chunk_id).expect("chunk slot placed");
            if d.glyph_len == 0 {
                if let Some(old) = slot.compact.take() {
                    ca.free_slot(&old);
                }
                continue;
            }
            if slot.epoch == epoch && slot.compact.is_some() {
                continue;
            }
            if let Some(cslot) = slot.compact.as_deref_mut()
                && d.glyph_len <= cslot.glyph_cap
                && d.style_blocks <= cslot.style_blocks
            {
                if d.style_blocks < cslot.style_blocks {
                    ca.styles.free(
                        cslot.style_offset + d.style_blocks,
                        cslot.style_blocks - d.style_blocks,
                    );
                }
                let (goff, gcap, soff) = (cslot.glyph_offset, cslot.glyph_cap, cslot.style_offset);
                cslot.reset_range(goff, d.glyph_len, gcap, soff, d.style_blocks, d.has_lcd);
                continue;
            }
            let old = slot.compact.take();
            if let Some(prev) = old.as_deref() {
                ca.free_slot(prev);
            }
            let gcap = bucket_capacity(d.glyph_len);
            let Some(goff) = ca.glyphs.alloc(gcap) else {
                return (true, compacted);
            };
            let Some(soff) = ca.styles.alloc(d.style_blocks) else {
                return (true, compacted);
            };
            if !style_range_fits_u32_offset(soff, d.style_blocks, stride) {
                return (true, compacted);
            }
            slot.compact = Some(match old {
                Some(mut boxed) => {
                    boxed.reset_range(goff, d.glyph_len, gcap, soff, d.style_blocks, d.has_lcd);
                    boxed
                }
                None => Box::new(ChunkCompactSlot::new(
                    goff,
                    d.glyph_len,
                    gcap,
                    soff,
                    d.style_blocks,
                    d.has_lcd,
                )),
            });
        }
        (
            (ca.glyphs.total_cap as usize) > cg_vb_cap || ca.styles.total_cap > cg_sb_cap,
            compacted,
        )
    }

    pub(super) fn repack_and_ensure_wide(
        &mut self,
        device: &rune_gpu::Device,
        chunks: &[DrawChunkRef<'_>],
        demand: &[ChunkDemand],
        force_recreate: bool,
    ) -> bool {
        let mut packed = 0u32;
        for (c, d) in chunks.iter().zip(demand) {
            if !c.instances.is_empty() && d.wide_len > 0 {
                let Some(next) = packed.checked_add(bucket_capacity(d.wide_len)) else {
                    return false;
                };
                packed = next;
            }
        }
        self.reset_slots();
        let min_bytes = (INITIAL_CHUNK_CAP as u64).saturating_mul(size_of::<Instance>() as u64);
        let used_bytes = u64::from(packed).saturating_mul(size_of::<Instance>() as u64);
        if packed > 0 {
            let target_cap = (packed as usize).max(INITIAL_CHUNK_CAP);
            match self.buffer.as_mut() {
                Some(buf) if !force_recreate
                    && buf.buffer().size() > min_bytes
                    && used_bytes.max(min_bytes).saturating_mul(4) <= buf.buffer().size() =>
                {
                    let _ = buf.shrink_if_oversized(device, used_bytes, min_bytes);
                }
                Some(buf) => {
                    let _ = buf.ensure_or_recreate(device, target_cap, force_recreate);
                }
                None => {
                    self.buffer = Some(GrowBuffer::new(
                        device,
                        "chunk_instances",
                        rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
                        size_of::<Instance>(),
                        target_cap,
                        0,
                    ));
                }
            }
        } else if !force_recreate
            && let Some(buf) = self.buffer.as_mut()
            && buf.buffer().size() > min_bytes
            && min_bytes.saturating_mul(4) <= buf.buffer().size()
        {
            let _ = buf.shrink_if_oversized(device, 0, min_bytes);
        }
        for (c, d) in chunks.iter().zip(demand) {
            let len = c.instances.len() as u32;
            if len == 0 {
                continue;
            }
            let cap = bucket_capacity(d.wide_len);
            let Some(offset) = self.wide.alloc(cap) else {
                return false;
            };
            self.slots
                .insert(c.chunk_id, ChunkSlot::empty(offset, len, cap, 0, self.frame, 0));
        }
        true
    }

    /// Returns `(live_glyphs, packed_glyph_cap, style_blocks, has_lcd)` across surviving compacted
    /// chunk slots, excluding evicted holes inside the compact range pools.
    #[inline]
    pub(crate) fn packed_compact_usage(&self) -> (u64, u64, u32, bool) {
        if self.compact.is_none() {
            return (0, 0, 0, false);
        }
        let mut live_glyphs = 0u64;
        let mut packed_glyphs = 0u64;
        let mut styles = 0u32;
        let mut has_lcd = false;
        for s in self.slots.values() {
            if let Some(cs) = s.compact.as_deref() {
                live_glyphs = live_glyphs.saturating_add(u64::from(cs.glyph_len));
                packed_glyphs = packed_glyphs.saturating_add(u64::from(cs.glyph_cap));
                styles = styles.saturating_add(cs.style_blocks);
                has_lcd |= cs.has_lcd;
            }
        }
        (live_glyphs, packed_glyphs, styles, has_lcd)
    }

    /// Drops `self.buffer` during idle trim when no surviving slot holds wide capacity or when the
    /// allocation is at least `4×` the packed wide capacity (floored at `INITIAL_CHUNK_CAP × 128 B`).
    ///
    /// Resets slots and deactivates the arena instead of allocating a replacement buffer while
    /// idle; callers must invalidate upload baselines and sync the upload heap gauge when this
    /// returns `true`.
    pub(crate) fn shrink_oversized_gpu_buffer(&mut self) -> bool {
        let Some(buf) = self.buffer.as_ref() else {
            return false;
        };
        let packed_wide = self
            .slots
            .values()
            .fold(0u64, |acc, s| acc.saturating_add(u64::from(s.cap)));
        let min_bytes = (INITIAL_CHUNK_CAP as u64).saturating_mul(size_of::<Instance>() as u64);
        let used_bytes = packed_wide.saturating_mul(size_of::<Instance>() as u64);
        let cur_bytes = buf.buffer().size();
        let drop_oversized = cur_bytes > min_bytes
            && used_bytes
                .max(min_bytes)
                .checked_mul(4)
                .is_some_and(|threshold| cur_bytes >= threshold);
        if packed_wide != 0 && !drop_oversized {
            return false;
        }
        self.buffer = None;
        self.reset_slots();
        self.deactivate();
        self.wide.free.shrink_to_fit();
        self.active_chunks.shrink_to_fit();
        self.slots.shrink_to_fit();
        true
    }

    pub(super) fn repack_compact_and_ensure(
        &mut self,
        device: &rune_gpu::Device,
        cg: &mut CompactGlyphGpu,
        chunks: &[DrawChunkRef<'_>],
        demand: &[ChunkDemand],
        stride: u64,
        compact_force: bool,
    ) -> bool {
        let mut packed_glyphs = 0u32;
        let mut packed_styles = 0u32;
        for (c, d) in chunks.iter().zip(demand) {
            if c.instances.is_empty() || d.glyph_len == 0 {
                continue;
            }
            let Some(ng) = packed_glyphs.checked_add(bucket_capacity(d.glyph_len)) else {
                return false;
            };
            let Some(ns) = packed_styles.checked_add(d.style_blocks) else {
                return false;
            };
            packed_glyphs = ng;
            packed_styles = ns;
        }
        if packed_glyphs == 0 {
            self.invalidate_compact_slots(0);
            return true;
        }
        if !style_range_fits_u32_offset(0, packed_styles, stride) {
            return false;
        }
        let _ =
            cg.ensure_chunk_buffers(device, packed_glyphs as usize, packed_styles, compact_force);
        let gpu_gen = cg.buffer_generation();
        self.invalidate_compact_slots(gpu_gen);
        let ca = self
            .compact
            .get_or_insert_with(|| Box::new(ChunkCompactArena::new(gpu_gen)));
        ca.reset_pools(gpu_gen);
        let Self { slots, compact, .. } = self;
        let ca = compact.as_deref_mut().expect("compact arena allocated");
        for (c, d) in chunks.iter().zip(demand) {
            if c.instances.is_empty() || d.glyph_len == 0 {
                continue;
            }
            let gcap = bucket_capacity(d.glyph_len);
            let Some(goff) = ca.glyphs.alloc(gcap) else {
                return false;
            };
            let Some(soff) = ca.styles.alloc(d.style_blocks) else {
                return false;
            };
            let slot = slots.get_mut(&c.chunk_id).expect("chunk slot placed");
            slot.epoch = 0;
            slot.compact = Some(Box::new(ChunkCompactSlot::new(
                goff,
                d.glyph_len,
                gcap,
                soff,
                d.style_blocks,
                d.has_lcd,
            )));
        }
        true
    }
}
