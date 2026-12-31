//! `Renderer::prepare_chunks` upload orchestration, repacking, and flat fallback.

#![forbid(unsafe_code)]

use std::mem::size_of;
use std::sync::atomic::Ordering;

use super::compact::{PendingCompactScratch, scan_unready_candidate_flags};
use super::layout::{
    ChunkDemand, pack_missing_compact, scan_chunk_candidates, write_wide_excluding_runs,
};
use super::{
    ActiveChunk, ChunkArena, ChunkArenaStats, DrawChunkRef, INITIAL_CHUNK_CAP,
    compute_chunk_bounds,
};
use crate::draw::classify::COMPACT_GLYPH_BYTES;
use crate::draw::compact_glyph::{COMPACT_GLYPH_BUFFER_MIN_BYTES, CompactGlyphGpu};
use crate::upload::{Uploads, image_fast, surfaces};
use crate::{GlyphAtlas, Instance, Kind, Renderer, SpatialNode, draw, variant};

#[inline]
fn is_chunk_ineligible_instance(inst: &Instance) -> bool {
    matches!(
        inst.kind(),
        Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect)
    )
}

fn has_duplicate_chunk_ids(chunks: &[DrawChunkRef<'_>], ids: &mut Vec<u64>) -> bool {
    if chunks.len() <= 32 {
        for (i, c) in chunks.iter().enumerate() {
            if chunks[i + 1..].iter().any(|o| o.chunk_id == c.chunk_id) {
                return true;
            }
        }
        return false;
    }
    ids.clear();
    ids.extend(chunks.iter().map(|c| c.chunk_id));
    ids.sort_unstable();
    let dup = ids.windows(2).any(|w| w[0] == w[1]);
    ids.clear();
    dup
}

impl Renderer {
    /// Uploads only dirty or new content-local draw chunks into persistent slices of `ChunkArena`
    /// and updates dirty `48 B` [`SpatialNode`] slots. Falls back cleanly to [`Self::prepare_ui`]
    /// for empty streams, `FlatCore`, duplicate `chunk_id`s, or chunks containing `Kind::Layer`,
    /// `Kind::LayerEnd`, `Kind::BackdropBlur`, or `Kind::Effect`.
    #[doc(hidden)]
    pub fn prepare_chunks(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        spatial_nodes: &[SpatialNode],
        chunks: &[DrawChunkRef<'_>],
        viewport: (u32, u32),
    ) {
        if cfg!(not(any(feature = "uber-shaders", test)))
            || matches!(self.uber, variant::Uber::FlatCore)
            || !self.supports_first_instance
        {
            self.prepare_chunks_fallback(device, queue, atlas, spatial_nodes, chunks, viewport);
            return;
        }
        let (has_dup, id_scratch_changed) = if chunks.len() > 32
            && let Some(arena) = self.uploads.chunks.as_deref_mut()
        {
            let prev_cap = arena.id_scratch.capacity();
            let dup = has_duplicate_chunk_ids(chunks, &mut arena.id_scratch);
            (dup, arena.id_scratch.capacity() != prev_cap)
        } else {
            let mut local = Vec::new();
            (has_duplicate_chunk_ids(chunks, &mut local), false)
        };
        if has_dup {
            self.prepare_chunks_fallback(device, queue, atlas, spatial_nodes, chunks, viewport);
            return;
        }
        let mut total_len = 0usize;
        let mut first_inst = None;
        for c in chunks {
            let Some(next) = total_len.checked_add(c.instances.len()) else {
                self.prepare_chunks_fallback(device, queue, atlas, spatial_nodes, chunks, viewport);
                return;
            };
            total_len = next;
            if first_inst.is_none() {
                first_inst = c.instances.first().copied();
            }
        }
        if total_len == 0 || u32::try_from(total_len).is_err() {
            self.prepare_chunks_fallback(device, queue, atlas, spatial_nodes, chunks, viewport);
            return;
        }
        let atlas_reset_pending = self.uploads.atlas_resets != atlas.resets();
        let staging_lost_pending = self
            .uploads
            .staging
            .as_ref()
            .is_some_and(|s| s.lost() != self.uploads.lost.0);
        let cache_valid = !atlas_reset_pending && !staging_lost_pending;
        for c in chunks {
            if c.instances.is_empty() {
                continue;
            }
            let hit = cache_valid
                && self.uploads.chunks.as_deref().is_some_and(|a| {
                    a.last_atlas_resets == self.uploads.atlas_resets && a.is_hit(c)
                });
            if !hit && c.instances.iter().any(is_chunk_ineligible_instance) {
                self.prepare_chunks_fallback(device, queue, atlas, spatial_nodes, chunks, viewport);
                return;
            }
        }

        let retain_cpu = self.uploads.retain_cpu_for_handover;
        let byte_source = self.srgb_blend
            && matches!(
                self.format,
                rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Rgba8Unorm
            );
        let preamble = self.prepare_atlas_preamble(device, queue, atlas, retain_cpu, false, true);
        let staging = preamble.staging;
        if preamble.atlas_reset || preamble.host_lost {
            self.uploads.invalidate_chunk_arena();
        }
        let atlas_resets_now = self.uploads.atlas_resets;
        let outstanding = self.uploads.outstanding_encoders.load(Ordering::Acquire);
        let was_chunk_mode = self.uploads.is_chunk_mode_active();
        if self.armed() {
            self.disarm_damage();
        }
        self.uploads.patched = false;
        if !was_chunk_mode {
            self.clear_damage_verified_prefix();
            self.forget_compact_glyphs();
            self.uploads.clear_flat_baseline_for_chunks();
            self.effects.clear();
            self.image_batches.clear();
            self.kinds.clear();
            self.uploads.has_layers = false;
            self.uploads.first_layer = None;
            self.uploads.batched = false;
            self.backdrops.clear();
        }
        let held_paint = self
            .uploads
            .next
            .take()
            .and_then(|(paint, _, (_, len))| (len == total_len).then_some((paint, total_len)));
        self.uploads.next_prefix = None;

        let (any_cand, any_lcd_cand) = if self.compact_glyphs_allowed() {
            scan_chunk_candidates(
                self.uploads.chunks.as_deref(),
                atlas_resets_now,
                chunks,
                self.compact_lcd_wanted(),
            )
        } else {
            (false, false)
        };
        let compact_mode = self.ensure_compact_glyphs_for_chunks(device, any_cand, any_lcd_cand);

        let mut fallback_after_preamble = false;
        #[cfg(any(target_os = "android", target_os = "linux"))]
        let mut chunk_pinned_seen = 0u16;
        #[cfg(any(target_os = "android", target_os = "linux"))]
        let track_pinned = !self.pinned_building.demand.is_saturated();
        let heap_changed = {
            let Uploads {
                chunks: arena_slot,
                promoted,
                ..
            } = &mut self.uploads;
            let mut compact_gpu = compact_mode
                .ready
                .then(|| self.compact_glyphs.active_mut())
                .flatten();
            let cg_heap_before = compact_gpu.as_deref().map_or(0, CompactGlyphGpu::heap_bytes);
            let promoted_cap_before = promoted.capacity();
            let newly_allocated = arena_slot.is_none();
            let arena =
                arena_slot.get_or_insert_with(|| Box::new(ChunkArena::new(atlas_resets_now)));
            let prev_heap = arena.heap_bytes();
            let _ = arena.sync_atlas_resets(atlas_resets_now);
            if arena.compact.is_some()
                && (!compact_mode.ready || arena.compact_gpu_generation() != compact_mode.gpu_gen)
            {
                arena.invalidate_compact_slots(compact_mode.gpu_gen);
            }
            arena.advance_frame();
            let any_dirty = (arena.buffer.is_none() && arena.wide.total_cap > 0)
                || (compact_mode.ready && compact_mode.force_recreate && arena.has_any_compact())
                || chunks.iter().any(|c| {
                    if c.instances.is_empty() {
                        arena.has_nonempty_slot(c.chunk_id)
                    } else {
                        !arena.is_hit_for_compact(c, compact_mode.ready, compact_mode.allow_lcd)
                    }
                });
            let mut demand = std::mem::take(&mut arena.demand_scratch);
            demand.clear();
            let mut pending = if any_dirty {
                let _ = arena.evict_stale();
                let mut scratch = arena.take_pending();
                scratch.clear();
                demand.reserve(chunks.len());
                for c in chunks {
                    let len = c.instances.len() as u32;
                    if len == 0 {
                        demand.push(ChunkDemand::default());
                        continue;
                    }
                    if arena.is_hit_for_compact(c, compact_mode.ready, compact_mode.allow_lcd) {
                        let s = arena.slots.get(&c.chunk_id).expect("hit chunk slot");
                        demand.push(ChunkDemand {
                            wide_len: s.wide_len(),
                            glyph_len: s.compact_glyph_len(),
                            style_blocks: s.compact_style_blocks(),
                            compact_flags: s.compact_flags,
                            has_lcd: s.has_compact_lcd(),
                            pending_idx: None,
                            is_hit: true,
                        });
                        continue;
                    }
                    if let Some(cg) = compact_gpu.as_deref_mut() {
                        let (packed, flags) = scratch.try_pack_chunk(
                            &mut cg.plan,
                            c.instances,
                            compact_mode.allow_lcd,
                            compact_mode.stride,
                        );
                        match packed {
                            Some((entry_idx, glyph_len, style_blocks, has_lcd)) => {
                                demand.push(ChunkDemand {
                                    wide_len: len - glyph_len,
                                    glyph_len,
                                    style_blocks,
                                    compact_flags: flags,
                                    has_lcd,
                                    pending_idx: Some(entry_idx),
                                    is_hit: false,
                                });
                            }
                            None => {
                                demand.push(ChunkDemand {
                                    wide_len: len,
                                    compact_flags: flags,
                                    ..ChunkDemand::default()
                                });
                            }
                        }
                    } else {
                        demand.push(ChunkDemand {
                            wide_len: len,
                            compact_flags: scan_unready_candidate_flags(c.instances),
                            ..ChunkDemand::default()
                        });
                    }
                }
                let force_recreate = preamble.unsubmitted_flush;
                let compact_force = force_recreate || compact_mode.force_recreate;
                let (mut need_wide_repack, wide_compacted) =
                    arena.stage_wide_layout(chunks, &demand, force_recreate, outstanding);
                let (need_compact_repack, compact_compacted) =
                    if let Some(cg) = compact_gpu.as_deref() {
                        if need_wide_repack {
                            (demand.iter().any(|d| d.glyph_len > 0), false)
                        } else {
                            arena.stage_compact_layout(
                                chunks,
                                &demand,
                                cg.vertex_buffer.capacity(),
                                cg.style_capacity_blocks(),
                                compact_mode.stride,
                                compact_mode.gpu_gen,
                                compact_force,
                                outstanding,
                            )
                        }
                    } else {
                        (false, false)
                    };
                if let Some(cg) = compact_gpu.as_deref_mut()
                    && (need_wide_repack
                        || need_compact_repack
                        || wide_compacted
                        || compact_compacted)
                {
                    let only_inv = !(need_wide_repack || need_compact_repack);
                    need_wide_repack |= pack_missing_compact(
                        arena,
                        chunks,
                        &mut demand,
                        &mut scratch,
                        &mut cg.plan,
                        compact_mode,
                        only_inv,
                    );
                }
                let mut wide_buf_replaced = false;
                if need_wide_repack {
                    if !arena.repack_and_ensure_wide(device, chunks, &demand, force_recreate) {
                        fallback_after_preamble = true;
                    }
                } else if let Some(buf) = arena.buffer.as_mut() {
                    let used_bytes = u64::from(arena.wide.total_cap)
                        .saturating_mul(size_of::<Instance>() as u64);
                    let min_bytes =
                        (INITIAL_CHUNK_CAP as u64).saturating_mul(size_of::<Instance>() as u64);
                    let cur_bytes = buf.buffer().size();
                    let want_shrink = outstanding == 0
                        && (wide_compacted
                            || (cur_bytes > min_bytes
                                && used_bytes.max(min_bytes).saturating_mul(4) <= cur_bytes));
                    if want_shrink {
                        wide_buf_replaced = buf.shrink_if_oversized(device, used_bytes, min_bytes);
                    } else if buf.ensure(device, arena.wide.total_cap as usize) {
                        wide_buf_replaced = true;
                    }
                    if wide_buf_replaced {
                        for s in arena.slots.values_mut() {
                            if s.cap > 0 {
                                s.epoch = 0;
                            }
                        }
                    }
                }
                let mut compact_buf_replaced = false;
                if !fallback_after_preamble
                    && let Some(cg) = compact_gpu.as_deref_mut()
                {
                    let any_compact = demand.iter().any(|d| d.glyph_len > 0);
                    if need_compact_repack || (need_wide_repack && any_compact) {
                        if !arena.repack_compact_and_ensure(
                            device,
                            cg,
                            chunks,
                            &demand,
                            compact_mode.stride,
                            compact_force,
                        ) {
                            fallback_after_preamble = true;
                        }
                    } else if any_compact {
                        let replaced = if let Some(ca) = arena.compact.as_deref_mut() {
                            let total_g = ca.glyphs.total_cap;
                            let total_s = ca.styles.total_cap;
                            let vb_size = cg.vertex_buffer.buffer().size();
                            let want_shrink = outstanding == 0
                                && (compact_compacted
                                    || (vb_size > COMPACT_GLYPH_BUFFER_MIN_BYTES
                                        && u64::from(total_g)
                                            .saturating_mul(COMPACT_GLYPH_BYTES)
                                            .max(COMPACT_GLYPH_BUFFER_MIN_BYTES)
                                            .saturating_mul(4)
                                            <= vb_size)
                                    || (cg.style_capacity_blocks() > 1
                                        && cg.style_capacity_blocks()
                                            >= total_s.max(1).saturating_mul(4)));
                            let r = if want_shrink {
                                cg.shrink_chunk_buffers_if_oversized(
                                    device,
                                    u64::from(total_g),
                                    total_s,
                                )
                            } else {
                                cg.ensure_chunk_buffers(device, total_g as usize, total_s, false)
                            };
                            if r {
                                ca.gpu_generation = cg.buffer_generation();
                            }
                            r
                        } else {
                            false
                        };
                        if replaced {
                            compact_buf_replaced = true;
                            for s in arena.slots.values_mut() {
                                if s.compact.is_some() {
                                    s.epoch = 0;
                                }
                            }
                        }
                    }
                    if !fallback_after_preamble
                        && (wide_buf_replaced || compact_buf_replaced)
                        && pack_missing_compact(
                            arena,
                            chunks,
                            &mut demand,
                            &mut scratch,
                            &mut cg.plan,
                            compact_mode,
                            true,
                        )
                    {
                        fallback_after_preamble = true;
                    }
                }
                if fallback_after_preamble {
                    arena.reset_slots();
                    arena.deactivate();
                    if let Some(cg) = compact_gpu.as_deref_mut() {
                        cg.clear_chunk_usage();
                    }
                }
                scratch
            } else {
                PendingCompactScratch::default()
            };
            if !fallback_after_preamble {
                let mut live_glyphs = 0u64;
                let mut live_style_blocks = 0u32;
                let mut live_has_lcd = false;
                {
                    let ChunkArena {
                        buffer,
                        slots,
                        active_chunks,
                        global_chunk_epoch,
                        frame,
                        chunk_hits,
                        chunk_misses,
                        chunk_bytes_uploaded,
                        ..
                    } = &mut **arena;
                    let mut scratch_effects = Vec::new();
                    let mut first_layer = None;
                    active_chunks.clear();
                    let mut logical = 0u32;
                    for (idx, c) in chunks.iter().enumerate() {
                        let len = c.instances.len() as u32;
                        if len == 0 {
                            continue;
                        }
                        let slot = slots.get_mut(&c.chunk_id).expect("chunk slot placed");
                        slot.last_used_frame = *frame;
                        if !any_dirty
                            || (slot.epoch == *global_chunk_epoch
                                && slot.revision == c.revision
                                && slot.len == len)
                        {
                            *chunk_hits = chunk_hits.saturating_add(1);
                        } else {
                            let d = demand[idx];
                            slot.len = len;
                            slot.revision = c.revision;
                            slot.epoch = *global_chunk_epoch;
                            slot.compact_flags = d.compact_flags;
                            surfaces::batch_tables(
                                &mut slot.kinds,
                                &mut slot.batches,
                                &mut scratch_effects,
                                &mut first_layer,
                                c.instances,
                            );
                            #[cfg(any(target_os = "android", target_os = "linux"))]
                            if track_pinned {
                                chunk_pinned_seen |= variant::demand::slots_for_kinds(&slot.kinds, false);
                            }
                            slot.bounds = compute_chunk_bounds(c.instances, &mut slot.block_bounds);
                            if let Some(entry_idx) = d.pending_idx {
                                let entry = &pending.entries[entry_idx as usize];
                                let runs = &pending.runs[entry.runs.clone()];
                                let run_sids = &pending.run_spatial_ids[entry.runs.clone()];
                                let glyphs = &pending.glyphs[entry.glyphs.clone()];
                                let styles = &pending.styles[entry.styles.clone()];
                                let cslot = slot.compact.as_deref_mut().expect("compact slot placed");
                                let cg = compact_gpu.as_deref().expect("compact gpu active");
                                let compact_bytes = cg.write_chunk_compact(
                                    &staging,
                                    cslot.glyph_offset,
                                    glyphs,
                                    cslot.style_offset,
                                    entry.style_blocks,
                                    styles,
                                );
                                cslot.runs.clear();
                                cslot.runs.extend_from_slice(runs);
                                cslot.run_spatial_ids.clear();
                                cslot.run_spatial_ids.extend_from_slice(run_sids);
                                let wide_bytes = if d.wide_len > 0 {
                                    let gpu_buf = buffer
                                        .as_ref()
                                        .expect("chunk wide buffer allocated")
                                        .buffer();
                                    write_wide_excluding_runs(
                                        gpu_buf,
                                        &staging,
                                        promoted,
                                        slot.offset,
                                        c.instances,
                                        &cslot.runs,
                                    )
                                } else {
                                    0
                                };
                                *chunk_bytes_uploaded = chunk_bytes_uploaded
                                    .saturating_add(wide_bytes)
                                    .saturating_add(compact_bytes);
                            } else {
                                debug_assert!(slot.compact.is_none());
                                let gpu_buf = buffer
                                    .as_ref()
                                    .expect("chunk wide buffer allocated")
                                    .buffer();
                                image_fast::write_promoted(
                                    gpu_buf,
                                    &staging,
                                    promoted,
                                    slot.offset as usize,
                                    c.instances,
                                );
                                *chunk_bytes_uploaded = chunk_bytes_uploaded.saturating_add(
                                    c.instances.len().saturating_mul(size_of::<Instance>()) as u64,
                                );
                            }
                            *chunk_misses = chunk_misses.saturating_add(1);
                        }
                        let wide_len = slot.wide_len();
                        live_glyphs = live_glyphs.saturating_add(u64::from(slot.compact_glyph_len()));
                        live_style_blocks =
                            live_style_blocks.saturating_add(slot.compact_style_blocks());
                        live_has_lcd |= slot.has_compact_lcd();
                        active_chunks.push(ActiveChunk {
                            chunk_id: c.chunk_id,
                            offset: slot.offset,
                            len,
                            wide_len,
                            logical_start: logical,
                        });
                        logical += len;
                    }
                }
                if !any_dirty {
                    let _ = arena.evict_stale();
                } else {
                    arena.put_pending(pending);
                }
                if let Some(cg) = compact_gpu {
                    cg.set_chunk_usage(live_glyphs, live_style_blocks, live_has_lcd);
                    if cg.heap_bytes() != cg_heap_before {
                        cg.sync_gauge();
                    }
                }
                arena.active = true;
                arena.held_paint = held_paint;
            } else {
                pending.clear();
            }
            demand.clear();
            arena.demand_scratch = demand;
            id_scratch_changed
                || newly_allocated
                || arena.heap_bytes() != prev_heap
                || promoted.capacity() != promoted_cap_before
        };
        if heap_changed {
            self.uploads.sync_gauge();
        }
        if fallback_after_preamble {
            self.prepare_chunks_fallback(device, queue, atlas, spatial_nodes, chunks, viewport);
            return;
        }
        #[cfg(any(target_os = "android", target_os = "linux"))]
        if chunk_pinned_seen != 0
            && self.pinned_building.demand.observe(chunk_pinned_seen)
            && self.first_frame_submitted()
        {
            self.sync_vulkan_pinned_demand(device);
        }
        let mode = (
            self.srgb_blend,
            byte_source,
            [self.fade_stops[0].to_bits(), self.fade_stops[1].to_bits()],
        );
        self.write_globals_if_needed(device, &staging, viewport, mode, byte_source);
        #[cfg(all(target_os = "windows", any(feature = "uber-shaders", test)))]
        self.pinned_building.warp.begin_prepare();
        self.set_spatial_nodes(spatial_nodes);
        self.flush_spatial_if_needed(&staging);
        #[cfg(all(target_os = "windows", any(feature = "uber-shaders", test)))]
        if self.prepare_warp_spatial_chunks_needs_flatten(device, chunks) {
            self.prepare_chunks_fallback(device, queue, atlas, spatial_nodes, chunks, viewport);
            return;
        }
        self.count = total_len as u32;
        self.ground = draw::ground::ground_of(first_inst.as_ref(), viewport, self.srgb_blend);
        if !was_chunk_mode
            || !self.layers.plan_is_empty()
            || self.layers.viewport != viewport
            || self.has_backdrop_blur()
            || !self.layers.effect_backdrops.planned.is_empty()
        {
            self.prepare_frame_layers(
                device,
                queue,
                &[],
                viewport,
                &staging,
                atlas,
                false,
                false,
                None,
                preamble.atlas_changed,
                preamble.bindings_before,
            );
            self.prepare_backdrops(device, viewport, true);
            self.prepare_backdrop_blur(
                device,
                queue,
                &[],
                viewport,
                byte_source,
                preamble.unsubmitted_flush,
                true,
            );
            self.prepare_effect_backdrops(&[], viewport);
        }
        if self.first_frame_submitted.load(Ordering::Acquire) {
            self.warm_effects(device);
        }
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
    }

    #[cold]
    #[inline(never)]
    fn prepare_chunks_fallback(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        spatial_nodes: &[SpatialNode],
        chunks: &[DrawChunkRef<'_>],
        viewport: (u32, u32),
    ) {
        self.uploads.deactivate_chunks();
        #[cfg(all(target_os = "windows", any(feature = "uber-shaders", test)))]
        self.pinned_building.warp.begin_prepare();
        self.set_spatial_nodes(spatial_nodes);
        let mut all = std::mem::take(&mut self.uploads.lists);
        all.clear();
        all.reserve(
            chunks
                .iter()
                .map(|c| c.instances.len())
                .fold(0usize, usize::saturating_add),
        );
        for c in chunks {
            all.extend_from_slice(c.instances);
        }
        self.register_direct_prepare_hooks(&all);
        self.uploads.next = None;
        self.uploads.next_prefix = None;
        self.prepare_ui(device, queue, atlas, &all, viewport);
        all.clear();
        self.uploads.lists = all;
        self.uploads.sync_gauge();
    }

    /// Returns whether the renderer currently has a lazy [`ChunkArena`] allocated.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)]
    pub fn has_chunk_arena(&self) -> bool {
        self.uploads.chunks.is_some()
    }

    /// Returns whether the last prepare installed an active chunk-mode draw list.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)]
    pub fn is_chunk_mode_active(&self) -> bool {
        self.uploads.is_chunk_mode_active()
    }

    /// Returns cumulative spatial-node and chunk-arena upload counters (`0` when unused).
    #[inline]
    #[doc(hidden)]
    pub fn chunk_arena_stats(&self) -> ChunkArenaStats {
        let mut stats = self
            .uploads
            .chunks
            .as_deref()
            .map_or_default(ChunkArena::stats);
        stats.spatial_bytes_uploaded = self
            .uploads
            .spatial
            .as_deref()
            .map_or(0, |sp| sp.bytes_uploaded);
        stats
    }

    /// Resets cumulative spatial-node and chunk-arena upload counters when allocated.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)]
    pub fn reset_chunk_arena_stats(&mut self) {
        if let Some(arena) = self.uploads.chunks.as_deref_mut() {
            arena.reset_stats();
        }
        if let Some(sp) = self.uploads.spatial.as_deref_mut() {
            sp.bytes_uploaded = 0;
        }
    }
}
