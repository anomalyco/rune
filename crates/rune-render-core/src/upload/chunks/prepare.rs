//! `Renderer::prepare_chunks` upload orchestration, repacking, and flat fallback.

#![forbid(unsafe_code)]

use std::mem::size_of;
use std::sync::atomic::Ordering;

use rune_staging::GrowBuffer;

use super::{
    ActiveChunk, ChunkArena, ChunkArenaStats, ChunkSlot, DrawChunkRef, INITIAL_CHUNK_CAP,
    LocalBounds, bucket_capacity, compute_chunk_bounds,
};
use crate::upload::{Uploads, image_fast, surfaces};
use crate::{GlyphAtlas, Instance, Kind, Renderer, SpatialNode, draw, variant};

#[inline]
fn is_chunk_ineligible_instance(inst: &Instance) -> bool {
    matches!(
        inst.kind(),
        Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect)
    )
}

fn has_duplicate_chunk_ids(chunks: &[DrawChunkRef<'_>]) -> bool {
    if chunks.len() <= 32 {
        for (i, c) in chunks.iter().enumerate() {
            if chunks[i + 1..].iter().any(|o| o.chunk_id == c.chunk_id) {
                return true;
            }
        }
        return false;
    }
    let mut ids: Vec<u64> = chunks.iter().map(|c| c.chunk_id).collect();
    ids.sort_unstable();
    ids.windows(2).any(|w| w[0] == w[1])
}

impl ChunkArena {
    fn stage_slot_layout(
        &mut self,
        chunks: &[DrawChunkRef<'_>],
        force_recreate: bool,
        outstanding: usize,
    ) -> (bool, bool) {
        let Some(buf) = self.buffer.as_ref() else {
            return (true, false);
        };
        if force_recreate {
            return (true, false);
        }
        let buf_cap = buf.capacity();
        let compacted = self.compact_if_needed(outstanding);
        for c in chunks {
            let len = c.instances.len() as u32;
            if len == 0 {
                if let Some(old) = self.slots.remove(&c.chunk_id) {
                    self.free_range(old.offset, old.cap);
                }
            } else if !self.is_hit(c)
                && self.slots.get(&c.chunk_id).is_some_and(|s| len > s.cap)
                && let Some(old) = self.slots.remove(&c.chunk_id)
            {
                self.free_range(old.offset, old.cap);
            }
        }
        for c in chunks {
            let len = c.instances.len() as u32;
            if len == 0 || self.slots.contains_key(&c.chunk_id) {
                continue;
            }
            let cap = bucket_capacity(len);
            let Some(offset) = self.alloc_range(cap) else {
                return (true, compacted);
            };
            self.slots.insert(
                c.chunk_id,
                ChunkSlot {
                    offset,
                    len,
                    cap,
                    revision: 0,
                    last_used_frame: self.frame,
                    epoch: 0,
                    kinds: Vec::new(),
                    batches: Vec::new(),
                    bounds: LocalBounds::Unbounded,
                    block_bounds: Vec::new(),
                },
            );
        }
        (self.total_cap as usize > buf_cap, compacted)
    }

    fn repack_and_ensure(
        &mut self,
        device: &rune_gpu::Device,
        chunks: &[DrawChunkRef<'_>],
        force_recreate: bool,
    ) -> bool {
        let mut packed = 0u32;
        for c in chunks {
            if !c.instances.is_empty() {
                let Some(next) = packed.checked_add(bucket_capacity(c.instances.len() as u32))
                else {
                    return false;
                };
                packed = next;
            }
        }
        self.reset_slots();
        let target_cap = (packed as usize).max(INITIAL_CHUNK_CAP);
        match self.buffer.as_mut() {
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
        for c in chunks {
            let len = c.instances.len() as u32;
            if len == 0 {
                continue;
            }
            let cap = bucket_capacity(len);
            let Some(offset) = self.alloc_range(cap) else {
                return false;
            };
            self.slots.insert(
                c.chunk_id,
                ChunkSlot {
                    offset,
                    len,
                    cap,
                    revision: 0,
                    last_used_frame: self.frame,
                    epoch: 0,
                    kinds: Vec::new(),
                    batches: Vec::new(),
                    bounds: LocalBounds::Unbounded,
                    block_bounds: Vec::new(),
                },
            );
        }
        true
    }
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
            || has_duplicate_chunk_ids(chunks)
        {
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
            self.reset_compact_glyphs_to_inactive();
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

        let mut fallback_after_preamble = false;
        let heap_changed = {
            let Uploads {
                chunks: arena_slot,
                promoted,
                ..
            } = &mut self.uploads;
            let promoted_cap_before = promoted.capacity();
            let newly_allocated = arena_slot.is_none();
            let arena =
                arena_slot.get_or_insert_with(|| Box::new(ChunkArena::new(atlas_resets_now)));
            let prev_heap = arena.heap_bytes();
            let _ = arena.sync_atlas_resets(atlas_resets_now);
            arena.advance_frame();
            let any_dirty = arena.buffer.is_none()
                || chunks.iter().any(|c| {
                    if c.instances.is_empty() {
                        arena.has_nonempty_slot(c.chunk_id)
                    } else {
                        !arena.is_hit(c)
                    }
                });
            if any_dirty {
                let _ = arena.evict_stale();
                let force_recreate = preamble.unsubmitted_flush;
                let (need_repack, compacted) =
                    arena.stage_slot_layout(chunks, force_recreate, outstanding);
                if need_repack {
                    if !arena.repack_and_ensure(device, chunks, force_recreate) {
                        arena.deactivate();
                        fallback_after_preamble = true;
                    }
                } else if compacted && let Some(buf) = arena.buffer.as_mut() {
                    let used_bytes =
                        u64::from(arena.total_cap).saturating_mul(size_of::<Instance>() as u64);
                    let min_bytes =
                        (INITIAL_CHUNK_CAP as u64).saturating_mul(size_of::<Instance>() as u64);
                    if buf.shrink_if_oversized(device, used_bytes, min_bytes) {
                        for s in arena.slots.values_mut() {
                            s.epoch = 0;
                        }
                    }
                } else if let Some(buf) = arena.buffer.as_mut()
                    && buf.ensure(device, arena.total_cap as usize)
                {
                    for s in arena.slots.values_mut() {
                        s.epoch = 0;
                    }
                }
            }
            if !fallback_after_preamble {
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
                let gpu_buf = buffer.as_ref().expect("chunk buffer allocated").buffer();
                let mut scratch_effects = Vec::new();
                let mut first_layer = None;
                active_chunks.clear();
                let mut logical = 0u32;
                for c in chunks {
                    let len = c.instances.len() as u32;
                    if len == 0 {
                        continue;
                    }
                    let slot = slots.get_mut(&c.chunk_id).expect("chunk slot placed");
                    slot.last_used_frame = *frame;
                    if slot.epoch == *global_chunk_epoch
                        && slot.revision == c.revision
                        && slot.len == len
                    {
                        *chunk_hits = chunk_hits.saturating_add(1);
                    } else {
                        slot.len = len;
                        slot.revision = c.revision;
                        slot.epoch = *global_chunk_epoch;
                        surfaces::batch_tables(
                            &mut slot.kinds,
                            &mut slot.batches,
                            &mut scratch_effects,
                            &mut first_layer,
                            c.instances,
                        );
                        slot.bounds = compute_chunk_bounds(c.instances, &mut slot.block_bounds);
                        image_fast::write_promoted(
                            gpu_buf,
                            &staging,
                            promoted,
                            slot.offset as usize,
                            c.instances,
                        );
                        *chunk_misses = chunk_misses.saturating_add(1);
                        *chunk_bytes_uploaded = chunk_bytes_uploaded.saturating_add(
                            c.instances.len().saturating_mul(size_of::<Instance>()) as u64,
                        );
                    }
                    active_chunks.push(ActiveChunk {
                        chunk_id: c.chunk_id,
                        offset: slot.offset,
                        len,
                        logical_start: logical,
                    });
                    logical += len;
                }
                if !any_dirty {
                    let _ = arena.evict_stale();
                }
                arena.active = true;
                arena.held_paint = held_paint;
            }
            newly_allocated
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
        let mode = (
            self.srgb_blend,
            byte_source,
            [self.fade_stops[0].to_bits(), self.fade_stops[1].to_bits()],
        );
        self.write_globals_if_needed(device, &staging, viewport, mode, byte_source);
        self.set_spatial_nodes(spatial_nodes);
        self.flush_spatial_if_needed(&staging);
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
