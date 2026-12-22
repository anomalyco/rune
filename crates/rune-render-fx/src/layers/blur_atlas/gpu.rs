//! GPU texture/buffer preparation, immutable sharp capture cache management (with per-tile
//! incremental `LoadOp::Load` for waking cohort tiles), 0/1/3-pass Direct/Reduced quad & uniform
//! deduplication, and lazy `TileCaptureSlot` projections.

use super::rebind::LayersBlurAtlasRebindSuperFxExt as _;
use super::capture::LayersBlurAtlasCaptureSuperFxExt as _;

use super::super::plan::{Disposition, rect_of};
use super::super::*;
use super::capture::{find_matching_occupied, tiles_overlap};
use super::rebind::{
    INITIAL_QUAD_CAP, INITIAL_REDUCED_QUAD_CAP, PageVertexNeeds, SlabEnsure, scratch_size_fits,
    trim_vec_cap,
};
use super::{
    ActiveAtlasTile, BlurAtlasPlan, BlurAtlasQuad, BlurCompositeSource, BlurPassUniform, BlurTier,
    COMPOSITE_MODE_REDUCED, COMPOSITE_MODE_SMALL_2D, CapturedTileRecord, PageCaptureMode,
    atlas_page_size, axis_aligned_positive_scale, blur_tier, make_blur_quad_ex,
    make_reduced_quads_ex, make_small_taps, write_direct_v_taps,
};

#[inline]
fn instances_bytes_eq(a: &[Instance], b: &[Instance]) -> bool {
    a.len() == b.len()
        && bytemuck::cast_slice::<Instance, u8>(a) == bytemuck::cast_slice::<Instance, u8>(b)
}

#[inline]
fn quads_bytes_eq(a: &[BlurAtlasQuad], b: &[BlurAtlasQuad]) -> bool {
    a.len() == b.len()
        && bytemuck::cast_slice::<BlurAtlasQuad, u8>(a)
            == bytemuck::cast_slice::<BlurAtlasQuad, u8>(b)
}

/// Byte-exact equality of `cached` against the concatenation `[a..., b..., c...]` with zero
/// temporary allocation.
#[inline]
pub(super) fn quads_bytes_eq_3(
    cached: &[BlurAtlasQuad],
    a: &[BlurAtlasQuad],
    b: &[BlurAtlasQuad],
    c: &[BlurAtlasQuad],
) -> bool {
    let Some(ab) = a.len().checked_add(b.len()) else {
        return false;
    };
    let Some(total) = ab.checked_add(c.len()) else {
        return false;
    };
    if cached.len() != total {
        return false;
    }
    let (c0, rest) = cached.split_at(a.len());
    let (c1, c2) = rest.split_at(b.len());
    quads_bytes_eq(c0, a) && quads_bytes_eq(c1, b) && quads_bytes_eq(c2, c)
}

/// Writes slots 1..=3 (`Pre`, `H`, `V`) of `pass_uniforms`, coalescing them into one staging
/// write at the default 256-byte stride without touching slot 0 (`Direct H`).
#[inline]
fn write_reduced_pass_uniforms(
    staging: &rune_staging::Staging,
    buffer: &rune_gpu::Buffer,
    stride: u64,
    uniforms: [BlurPassUniform; 3],
) {
    const S: usize = crate::layer_blur::MIN_UNIFORM_ALIGN as usize;
    const U: usize = std::mem::size_of::<BlurPassUniform>();
    if stride == S as u64 {
        let mut packed = [0u8; 2 * S + U];
        for (i, u) in uniforms.iter().enumerate() {
            packed[i * S..i * S + U].copy_from_slice(bytemuck::bytes_of(u));
        }
        staging.write_buffer(buffer, S as u64, &packed);
    } else {
        for (i, u) in uniforms.iter().enumerate() {
            staging.write_buffer(
                buffer,
                crate::layer_blur::uniform_slot_offset(i + 1, stride),
                bytemuck::bytes_of(u),
            );
        }
    }
}

/// Clears a page's draws, lookup slots, inner signatures, and CPU quad caches when vertex-slab
/// sizing overflows or an upload does not fit, so no stale output renders and the next frame retries.
fn fail_close_page_vertices(
    page: &mut super::AtlasPage,
    layer_map: &mut [Option<(u16, u32)>],
    inner_sigs: &mut [Option<(u64, u64)>],
    tiles: &[super::PackedTile],
) {
    for tile in tiles {
        if let Some(slot) = layer_map.get_mut(tile.layer_index) { *slot = None; }
        if let Some(sig) = inner_sigs.get_mut(tile.layer_index) { *sig = None; }
    }
    page.tiles.clear(); page.capture_cmds.clear(); page.occupied_tiles.clear();
    page.capture_valid = false; page.capture_cmds_full = false; page.capture_mode = PageCaptureMode::Skip; page.skip_blur = true;
    page.direct_count = 0; page.direct_extent = [0, 0]; page.reduced_count = 0; page.reduced_extent = [0, 0];
    page.last_direct_quads.clear(); page.last_direct_extent = [0, 0];
    page.last_reduced_quads.clear(); page.last_reduced_extent = [0, 0];
    page.last_composite_quads.clear(); page.last_tier_mask = 0;
    page.primary_v_bind = None; page.primary_gen = 0; page.work_h_bind = None; page.work_gen = 0;
    page.encode_sync.invalidate();
}

impl LayersBlurAtlasGpuFxExt for crate::Renderer {
    /// Materializes or reuses atlas pages (strict `1.25×` padded-area slack cap), decides per-tile
    /// Pass 0 capture reuse (`Skip` / `Incremental` / `Full`) over an always-immutable sharp
    /// `page.texture`, uploads deduplicated 0/1/3-pass blur & composite quads/uniforms, and
    /// prepares lazy `TileCaptureSlot` projections for non-plain children.
    fn prepare_blur_atlas(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        instances: &[Instance],
        plan: BlurAtlasPlan,
        has_own_target_blur: bool,
    ) {
        let layer_fmt = self.layer_format();
        if plan.is_empty()
            || !self.breakers.blur_atlas.working()
            || self.layers.fx.layers_ref().is_none_or(|fx| {
                !fx.blur_atlas
                    .has_pipelines_for(layer_fmt, self.format, &self.extra)
            })
        {
            if let Some(fx) = self.layers.fx.layers_mut() {
                if fx.blur_atlas.has_targets() {
                    fx.blur_atlas.release_targets();
                } else {
                    fx.blur_atlas.scratch.clear_and_shrink();
                }
                fx.blur_atlas.prev_pool_clobbered = has_own_target_blur;
            }
            return;
        }
        let max_dim = self.max_texture_dim;
        let scratch_pages = plan
            .pages
            .iter()
            .filter(|p| p.direct_extent.is_some() || p.reduced_extent.is_some())
            .count();
        let pool_exclusive = scratch_pages <= 1 && !has_own_target_blur;
        let fx = self.layers.fx.layers_mut().unwrap();
        let prev_pool_clobbered = fx.blur_atlas.prev_pool_clobbered;

        let mut scratch = std::mem::take(&mut fx.blur_atlas.scratch);
        fx.blur_atlas.pages.truncate(plan.pages.len());
        scratch.page_reused.clear();
        scratch.page_reused.resize(plan.pages.len(), false);
        for (page_idx, packed) in plan.pages.iter().enumerate() {
            let need = packed.size;
            let have = self
                .layers
                .fx
                .layers_ref()
                .unwrap()
                .blur_atlas
                .pages
                .get(page_idx)
                .filter(|p| p.format == layer_fmt)
                .map(|p| [p.texture.width(), p.texture.height()]);
            let want = atlas_page_size(have, need, packed.reserved_padded_area, max_dim);
            if have == Some(want) {
                let p = &mut self.layers.fx.layers_mut().unwrap().blur_atlas.pages[page_idx];
                p.depth = packed.depth;
                p.active_size = need;
                scratch.page_reused[page_idx] = true;
            } else {
                let new_page = self.make_atlas_page(
                    device,
                    packed.depth,
                    want,
                    need,
                    layer_fmt,
                    packed.tiles.len().max(packed.cohort_slots.len()),
                );
                let fx = self.layers.fx.layers_mut().unwrap();
                if page_idx < fx.blur_atlas.pages.len() {
                    fx.blur_atlas.pages[page_idx] = new_page;
                } else {
                    fx.blur_atlas.pages.push(new_page);
                }
            }
        }
        let fx = self.layers.fx.layers_mut().unwrap();
        fx.blur_atlas.active_pages = plan.pages.len();
        fx.blur_atlas.layer_map.clear();
        fx.blur_atlas.layer_map.resize(fx.plan.len(), None);

        let ctx = self.descriptor_ctx(staging);
        self.layers.encode_tracker.prune_finished();
        let unsubmitted_flush = self
            .uploads
            .unsubmitted_flush
            .load(std::sync::atomic::Ordering::Acquire);
        let fade_stops = [
            crate::hash_bits::f32_bits(self.fade_stops[0]),
            crate::hash_bits::f32_bits(self.fade_stops[1]),
        ];

        scratch.inner_sigs.clear();
        scratch.inner_sigs.resize(self.layers.fx.layers_ref().unwrap().plan.len(), None);

        for (page_idx, packed) in plan.pages.iter().enumerate() {
            let page_w = packed.size[0] as f32;
            let page_h = packed.size[1] as f32;
            let proj_submitted = {
                let fx = self.layers.fx.layers_mut().unwrap();
                let page_slab_idx = fx.blur_atlas.pages[page_idx]
                    .capture
                    .slab_slot
                    .index();
                fx.slabs.write_projection_cached(
                    page_slab_idx,
                    [0.0, 0.0, page_w, page_h],
                    ctx,
                    &mut self.layers.descriptor_commit,
                );
                scratch.page_reused[page_idx]
                    && fx.slabs.projection_is_submitted(page_slab_idx, ctx)
            };

            // Step 1: Compute per-tile static capture sigs (page.texture is ALWAYS immutable).
            scratch.tile_sigs.clear();
            scratch.tile_sigs.reserve(packed.tiles.len());
            let mut page_image_mask = 0u64;
            for tile in &packed.tiles {
                let (csig, imask, needs_slot) = self.compute_tile_capture_sig(
                    tile.layer_index,
                    tile.capture_rect,
                    instances,
                    &scratch.inner_sigs,
                );
                page_image_mask |= imask;
                scratch.tile_sigs.push((csig, imask, needs_slot));
            }

            let fx = self.layers.fx.layers_mut().unwrap();
            let base_sync_ok = scratch.page_reused[page_idx]
                && proj_submitted
                && fx.blur_atlas.pages[page_idx].capture_valid
                && fx.blur_atlas.pages[page_idx].rendered_fade_stops == fade_stops
                && fx.blur_atlas.pages[page_idx].encode_sync.is_confirmed()
                && !unsubmitted_flush
                && !ctx.device_lost
                && fx.blur_atlas.pages[page_idx].encoded_lost_gen == ctx.lost_gen
                && fx.blur_atlas.pages[page_idx].encoded_error_gen == ctx.error_gen;

            scratch.tile_dirty.clear();
            scratch.tile_dirty.resize(packed.tiles.len(), true);
            let capture_mode = if base_sync_ok {
                let occupied = &fx.blur_atlas.pages[page_idx].occupied_tiles;
                let mut any_dirty = false;
                let mut need_full = false;
                for (si, tile) in packed.tiles.iter().enumerate() {
                    let (csig, _, _) = scratch.tile_sigs[si];
                    if find_matching_occupied(occupied, si, tile.atlas_pos, tile.size, tile.capture_rect, csig) {
                        scratch.tile_dirty[si] = false;
                    } else {
                        any_dirty = true;
                        let overlaps_existing = occupied
                            .iter()
                            .any(|o| tiles_overlap(tile.atlas_pos, tile.size, o.atlas_pos, o.size));
                        if overlaps_existing {
                            need_full = true;
                            break;
                        }
                    }
                }
                if need_full {
                    scratch.tile_dirty.fill(true);
                    PageCaptureMode::Full
                } else if any_dirty {
                    PageCaptureMode::Incremental
                } else {
                    PageCaptureMode::Skip
                }
            } else {
                PageCaptureMode::Full
            };

            // Resize lazy `tile_slots` to match `packed.tiles.len()`, allocating a `SlabSlot` ONLY
            // for tiles hosting a `ChildLayer` or `InlineCutout`.
            fx.blur_atlas.pages[page_idx]
                .tile_slots
                .resize_with(packed.tiles.len(), || None);
            for (si, tile) in packed.tiles.iter().enumerate() {
                if scratch.tile_sigs[si].2 {
                    if self.layers.fx.layers_ref().unwrap().blur_atlas.pages[page_idx].tile_slots[si].is_none() {
                        let ts = self.make_tile_capture_slot(device);
                        self.layers.fx.layers_mut().unwrap().blur_atlas.pages[page_idx].tile_slots[si] = Some(ts);
                    }
                    let fx = self.layers.fx.layers_mut().unwrap();
                    let slot_idx = fx.blur_atlas.pages[page_idx].tile_slots[si]
                        .as_ref()
                        .unwrap()
                        .slab_slot
                        .index();
                    let proj = [
                        tile.capture_rect[0] as f32 - tile.atlas_pos[0] as f32,
                        tile.capture_rect[1] as f32 - tile.atlas_pos[1] as f32,
                        page_w,
                        page_h,
                    ];
                    fx.slabs.write_projection_cached(
                        slot_idx,
                        proj,
                        ctx,
                        &mut self.layers.descriptor_commit,
                    );
                } else {
                    self.layers.fx.layers_mut().unwrap().blur_atlas.pages[page_idx].tile_slots[si] = None;
                }
            }

            if !packed.reduced_tiles.is_empty() {
                scratch.red_rect_by_slot.clear();
                scratch.red_rect_by_slot.resize(packed.tiles.len(), None);
                for &(tile_slot, red_pos, red_size) in &packed.reduced_tiles {
                    scratch.red_rect_by_slot[tile_slot] = Some([
                        red_pos[0] as f32,
                        red_pos[1] as f32,
                        red_size[0] as f32,
                        red_size[1] as f32,
                    ]);
                }
            }

            scratch.capture_inst_scratch.clear();
            scratch.nested_quad_scratch.clear();
            scratch.capture_cmd_scratch.clear();
            scratch.direct_scratch.clear();
            scratch.red_pre.clear();
            scratch.red_h.clear();
            scratch.red_v.clear();
            scratch.comp_scratch.clear();
            scratch.active_tiles.clear();

            let mut cur_bind = BatchBind::Image(0);
            for (slot_idx, tile) in packed.tiles.iter().enumerate() {
                let fx = self.layers.fx.layers_ref().unwrap();
                let l = fx.plan[tile.layer_index];
                let resting_rect = match fx.planner.dispositions[tile.layer_index] {
                    Disposition::BlurAtlas { rect } => rect,
                    _ => rect_of(l.edges),
                };
                let dst_rect = match axis_aligned_positive_scale(l.turn) {
                    Some([sx, sy, tx, ty]) => [
                        resting_rect[0] * sx + tx,
                        resting_rect[1] * sy + ty,
                        resting_rect[2] * sx,
                        resting_rect[3] * sy,
                    ],
                    None => resting_rect,
                };
                let tier = blur_tier(l.blur, tile.sub_size);
                let additive = l.blend == Blend::PlusLighter;
                let sub_src_rect = [
                    (tile.atlas_pos[0] + tile.sub_offset[0]) as f32,
                    (tile.atlas_pos[1] + tile.sub_offset[1]) as f32,
                    tile.sub_size[0] as f32,
                    tile.sub_size[1] as f32,
                ];
                let direct_dst_rect = [
                    tile.atlas_pos[0] as f32,
                    tile.atlas_pos[1] as f32,
                    tile.sub_size[0] as f32,
                    tile.sub_size[1] as f32,
                ];
                if tier == BlurTier::Direct {
                    scratch.direct_scratch.push(make_blur_quad_ex(
                        direct_dst_rect,
                        sub_src_rect,
                        l.blur,
                        additive,
                    ));
                }

                let mut quad = Instance::begin_layer(
                    dst_rect,
                    l.clip,
                    LayerSpec { opacity: l.opacity, blend: l.blend, ..Default::default() },
                );
                quad.fade = l.fade;
                quad.radii = l.hole;
                let source = match tier {
                    BlurTier::Small => {
                        quad.uv = sub_src_rect;
                        let (w0, border) = make_small_taps(l.blur);
                        quad.params[2] = w0;
                        quad.params[3] = COMPOSITE_MODE_SMALL_2D;
                        quad.border = border;
                        BlurCompositeSource::AtlasPage
                    }
                    BlurTier::Direct => {
                        quad.uv = direct_dst_rect;
                        write_direct_v_taps(&mut quad, l.blur);
                        BlurCompositeSource::DirectOut
                    }
                    BlurTier::Reduced => {
                        quad.uv = if packed.reduced_tiles.is_empty() {
                            sub_src_rect
                        } else {
                            scratch.red_rect_by_slot[slot_idx].unwrap_or(sub_src_rect)
                        };
                        quad.params[2] = 0.0;
                        quad.params[3] = COMPOSITE_MODE_REDUCED;
                        BlurCompositeSource::ReducedOut
                    }
                };
                scratch.comp_scratch.push(quad);
                let (csig, _, _) = scratch.tile_sigs[slot_idx];
                let (mut oh1, mut oh2) = csig;
                crate::hash_bits::mix_words(
                    &mut oh1,
                    &mut oh2,
                    &[
                        crate::hash_bits::f32_bits(l.blur),
                        crate::hash_bits::f32_bits(l.opacity),
                    ],
                );
                scratch.inner_sigs[tile.layer_index] = Some((oh1, oh2));

                scratch.active_tiles.push(ActiveAtlasTile {
                    layer_index: tile.layer_index,
                    rect: dst_rect,
                    capture_rect: tile.capture_rect,
                    atlas_pos: tile.atlas_pos,
                    size: tile.size,
                    sub_offset: tile.sub_offset,
                    sub_size: tile.sub_size,
                    tier,
                    source,
                    composite_quad: quad,
                });

                if scratch.tile_dirty[slot_idx] {
                    let dx = tile.atlas_pos[0] as f32 - tile.capture_rect[0] as f32;
                    let dy = tile.atlas_pos[1] as f32 - tile.capture_rect[1] as f32;
                    let tile_scissor = [tile.atlas_pos[0], tile.atlas_pos[1], tile.size[0], tile.size[1]];
                    self.collect_tile_capture_range(
                        instances,
                        l.begin + 1..l.end,
                        slot_idx as u32,
                        l.blend,
                        dx,
                        dy,
                        packed.size,
                        tile_scissor,
                        tile_scissor,
                        &mut cur_bind,
                        &mut scratch.capture_inst_scratch,
                        &mut scratch.nested_quad_scratch,
                        &mut scratch.capture_cmd_scratch,
                    );
                } else {
                    self.mark_skipped_tile_descendants(tile.layer_index);
                }
                self.layers.fx.layers_mut().unwrap().blur_atlas.layer_map[tile.layer_index] =
                    Some((page_idx as u16, slot_idx as u32));
            }

            let fx = self.layers.fx.layers_mut().unwrap();
            for &(tile_slot, red_pos, red_size) in &packed.reduced_tiles {
                let tile = packed.tiles[tile_slot];
                let l = fx.plan[tile.layer_index];
                let sub_src_rect = [
                    (tile.atlas_pos[0] + tile.sub_offset[0]) as f32,
                    (tile.atlas_pos[1] + tile.sub_offset[1]) as f32,
                    tile.sub_size[0] as f32,
                    tile.sub_size[1] as f32,
                ];
                let red_rect = [
                    red_pos[0] as f32,
                    red_pos[1] as f32,
                    red_size[0] as f32,
                    red_size[1] as f32,
                ];
                let [p, h, v, _] = make_reduced_quads_ex(
                    sub_src_rect,
                    red_rect,
                    l.blur,
                    l.blend == Blend::PlusLighter,
                );
                scratch.red_pre.push(p);
                scratch.red_h.push(h);
                scratch.red_v.push(v);
            }

            let pool_primary_gen = fx.blur_pool.primary_gen();
            let pool_work_gen = fx.blur_pool.work_gen();
            let new_direct_extent = packed.direct_extent.unwrap_or([0, 0]);
            let new_reduced_extent = packed.reduced_extent.unwrap_or([0, 0]);
            let tier_mask = u8::from(!scratch.direct_scratch.is_empty())
                | (u8::from(!scratch.red_pre.is_empty()) << 1);

            // Ensure dedicated output scratch textures ONLY when `!pool_exclusive` so `page.view`
            // stays 100% immutable without multi-page `ScratchPool` clobbering.
            let mut scratch_reallocated = false;
            if !pool_exclusive && !scratch.direct_scratch.is_empty() {
                let fits = fx.blur_atlas.pages[page_idx]
                    .direct_scratch
                    .as_ref()
                    .is_some_and(|(t, _)| {
                        t.format() == layer_fmt
                            && scratch_size_fits([t.width(), t.height()], new_direct_extent)
                    });
                if !fits {
                    let tex = Self::make_blur_scratch_tex(
                        device,
                        "blur atlas direct out",
                        new_direct_extent,
                        layer_fmt,
                    );
                    let sgen = fx.blur_atlas.alloc_scratch_gen();
                    let page = &mut fx.blur_atlas.pages[page_idx];
                    page.direct_scratch = Some(tex);
                    page.direct_scratch_gen = sgen;
                    fx.allocations += 1;
                    scratch_reallocated = true;
                }
            } else {
                let page = &mut fx.blur_atlas.pages[page_idx];
                if page.direct_scratch.take().is_some() {
                    page.direct_scratch_gen = 0;
                    scratch_reallocated = true;
                }
            }
            if !pool_exclusive && !scratch.red_pre.is_empty() {
                let fits = fx.blur_atlas.pages[page_idx]
                    .reduced_scratch
                    .as_ref()
                    .is_some_and(|(t, _)| {
                        t.format() == layer_fmt
                            && scratch_size_fits([t.width(), t.height()], new_reduced_extent)
                    });
                if !fits {
                    let tex = Self::make_blur_scratch_tex(
                        device,
                        "blur atlas reduced out",
                        new_reduced_extent,
                        layer_fmt,
                    );
                    let sgen = fx.blur_atlas.alloc_scratch_gen();
                    let pipelines = fx.blur_atlas
                        .pipelines
                        .as_ref()
                        .expect("breaker-validated blur atlas pipelines");
                    let page = &mut fx.blur_atlas.pages[page_idx];
                    let bind = pipelines.bind_blur_input_at(
                        device,
                        "blur atlas red h dedicated",
                        &tex.1,
                        &page.pass_uniforms,
                        crate::layer_blur::uniform_slot_offset(2, page.pass_uniform_stride),
                    );
                    page.reduced_scratch = Some(tex);
                    page.reduced_scratch_bind = Some(bind);
                    page.reduced_scratch_gen = sgen;
                    fx.allocations += 1;
                    scratch_reallocated = true;
                }
            } else {
                let page = &mut fx.blur_atlas.pages[page_idx];
                if page.reduced_scratch.take().is_some() {
                    page.reduced_scratch_bind = None;
                    page.reduced_scratch_gen = 0;
                    scratch_reallocated = true;
                }
            }

            let page = &mut fx.blur_atlas.pages[page_idx];
            let switched_mode = page.pool_exclusive != pool_exclusive;
            let direct_same = quads_bytes_eq(&page.last_direct_quads, &scratch.direct_scratch)
                && page.last_direct_extent == new_direct_extent
                && (page.last_tier_mask & 1) == (tier_mask & 1);
            let reduced_same = quads_bytes_eq_3(
                &page.last_reduced_quads,
                &scratch.red_pre,
                &scratch.red_h,
                &scratch.red_v,
            ) && page.last_reduced_extent == new_reduced_extent
                && (page.last_tier_mask & 2) == (tier_mask & 2);
            let outputs_intact = if pool_exclusive {
                !prev_pool_clobbered
                    && (scratch.direct_scratch.is_empty()
                        || (page.direct_comp_uses_pool && page.direct_comp_gen == pool_primary_gen))
                    && (scratch.red_pre.is_empty()
                        || (page.primary_gen == pool_primary_gen
                            && page.work_gen == pool_work_gen
                            && page.reduced_comp_uses_pool
                            && page.reduced_comp_gen == pool_work_gen))
            } else {
                !scratch_reallocated
            };
            let can_skip_blur = capture_mode == PageCaptureMode::Skip
                && !switched_mode
                && direct_same
                && reduced_same
                && outputs_intact;

            page.pool_exclusive = pool_exclusive;
            page.capture_mode = capture_mode;
            page.skip_blur = can_skip_blur;
            page.tiles.clear();
            page.tiles.extend_from_slice(&scratch.active_tiles);
            trim_vec_cap(&mut page.tiles, INITIAL_QUAD_CAP);
            page.capture_cmds.clear();
            page.capture_cmds.extend_from_slice(&scratch.capture_cmd_scratch);
            trim_vec_cap(&mut page.capture_cmds, INITIAL_QUAD_CAP);
            page.cohort_layout.clone_from(&packed.cohort_slots);
            page.direct_extent = new_direct_extent;
            page.direct_count = scratch.direct_scratch.len() as u32;
            page.reduced_extent = new_reduced_extent;
            page.reduced_count = scratch.red_pre.len() as u32;

            let comp_changed = !instances_bytes_eq(&page.last_composite_quads, &scratch.comp_scratch);
            let run_capture = capture_mode != PageCaptureMode::Skip;
            let Some(total_red) = (if reduced_same {
                Some(0)
            } else {
                scratch.red_pre.len().checked_add(scratch.red_h.len()).and_then(|n| n.checked_add(scratch.red_v.len()))
            }) else {
                fail_close_page_vertices(page, &mut fx.blur_atlas.layer_map, &mut scratch.inner_sigs, &packed.tiles);
                continue;
            };
            let needs = PageVertexNeeds {
                capture: run_capture.then_some(scratch.capture_inst_scratch.len()),
                nested: run_capture.then_some(scratch.nested_quad_scratch.len()),
                direct: (!direct_same).then_some(scratch.direct_scratch.len()),
                reduced: (!reduced_same).then_some(total_red),
                composite: comp_changed.then_some(scratch.comp_scratch.len()),
            };
            #[cfg(any(test, feature = "test-hooks"))]
            let slab_res = match fx.blur_atlas.max_vertex_slab_bytes_override {
                Some(limit) => page.vertices.ensure_with_limit(device, needs, limit),
                None => page.vertices.ensure(device, needs),
            };
            #[cfg(not(any(test, feature = "test-hooks")))]
            let slab_res = page.vertices.ensure(device, needs);
            let reallocated = match slab_res {
                SlabEnsure::Unchanged => false, SlabEnsure::Reallocated => true,
                SlabEnsure::Overflow => { fail_close_page_vertices(page, &mut fx.blur_atlas.layer_map, &mut scratch.inner_sigs, &packed.tiles); continue; }
            };
            let capture_ok = !run_capture || (page.vertices.write_capture(staging, &scratch.capture_inst_scratch)
                && page.vertices.write_nested(staging, &scratch.nested_quad_scratch));
            let comp_ok = !comp_changed && !reallocated
                || page.vertices.write_composite(staging, if comp_changed { &scratch.comp_scratch } else { &page.last_composite_quads });
            let direct_ok = direct_same && !reallocated
                || page.vertices.write_direct(staging, if !direct_same { &scratch.direct_scratch } else { &page.last_direct_quads });
            let reduced_ok = if !reduced_same { page.vertices.write_reduced_parts(staging, [&scratch.red_pre, &scratch.red_h, &scratch.red_v]) }
                else { !reallocated || page.vertices.write_reduced(staging, &page.last_reduced_quads) };
            if !(capture_ok && comp_ok && direct_ok && reduced_ok) {
                fail_close_page_vertices(page, &mut fx.blur_atlas.layer_map, &mut scratch.inner_sigs, &packed.tiles);
                continue;
            }
            page.capture_cmds_full = capture_mode == PageCaptureMode::Full;
            if run_capture {
                if capture_mode == PageCaptureMode::Full { page.occupied_tiles.clear(); }
                for (si, tile) in packed.tiles.iter().enumerate() {
                    if scratch.tile_dirty[si] {
                        let (csig, imask, _) = scratch.tile_sigs[si];
                        page.occupied_tiles.push(CapturedTileRecord {
                            atlas_pos: tile.atlas_pos, size: tile.size, captured_rect: tile.capture_rect,
                            capture_sig: csig, image_mask: imask,
                        });
                    }
                }
                trim_vec_cap(&mut page.occupied_tiles, INITIAL_QUAD_CAP);
            }
            if comp_changed {
                page.last_composite_quads.clear();
                page.last_composite_quads.extend_from_slice(&scratch.comp_scratch);
                trim_vec_cap(&mut page.last_composite_quads, INITIAL_QUAD_CAP);
            }
            if !direct_same {
                page.last_direct_quads.clear();
                page.last_direct_quads.extend_from_slice(&scratch.direct_scratch);
                trim_vec_cap(&mut page.last_direct_quads, INITIAL_QUAD_CAP);
                page.last_direct_extent = new_direct_extent;
            }
            if !reduced_same {
                page.last_reduced_quads.clear();
                page.last_reduced_quads.reserve(total_red);
                page.last_reduced_quads.extend_from_slice(&scratch.red_pre);
                page.last_reduced_quads.extend_from_slice(&scratch.red_h);
                page.last_reduced_quads.extend_from_slice(&scratch.red_v);
                trim_vec_cap(&mut page.last_reduced_quads, INITIAL_REDUCED_QUAD_CAP);
                page.last_reduced_extent = new_reduced_extent;
            }

            // `page.texture` is 100% immutable across every blur tier and configuration!
            page.capture_valid = true;
            page.rendered_fade_stops = fade_stops;
            page.rendered_image_mask = page_image_mask;

            let will_encode_blur = !can_skip_blur && (page.direct_count > 0 || page.reduced_count > 0);
            if run_capture || will_encode_blur {
                page.encoded_lost_gen = ctx.lost_gen;
                page.encoded_error_gen = ctx.error_gen;
                page.encode_sync.invalidate();
            }

            // Upload blur pass uniforms only when their stream changed (`pass_uniforms` is separate).
            let mut added_writes = 0usize;
            if !direct_same && !page.last_direct_quads.is_empty() {
                let dh = BlurPassUniform {
                    config: [page.direct_extent[0] as f32, page.direct_extent[1] as f32, 0.0, 0.0],
                };
                staging.write_buffer(&page.pass_uniforms, 0, bytemuck::bytes_of(&dh));
                added_writes += 1;
            }
            if !reduced_same && !page.last_reduced_quads.is_empty() {
                let rw = page.reduced_extent[0] as f32;
                let rh = page.reduced_extent[1] as f32;
                let u_pre = BlurPassUniform { config: [rw, rh, 2.0, 0.0] };
                let u_rh = BlurPassUniform { config: [rw, rh, 0.0, 0.0] };
                let u_rv = BlurPassUniform { config: [rw, rh, 1.0, 0.0] };
                write_reduced_pass_uniforms(staging, &page.pass_uniforms, page.pass_uniform_stride, [u_pre, u_rh, u_rv]);
                added_writes += 3;
            }
            page.last_tier_mask = tier_mask;
            let need_primary_v = page.reduced_count > 0;
            let need_work_h = pool_exclusive && page.reduced_count > 0;

            #[cfg(any(test, feature = "test-hooks"))]
            {
                fx.blur_atlas.uniform_writes += added_writes;
            }
            let _ = added_writes;

            let pipelines = fx.blur_atlas
                .pipelines
                .as_ref()
                .expect("breaker-validated blur atlas pipelines");
            let page = &mut fx.blur_atlas.pages[page_idx];
            if need_primary_v {
                if page.primary_v_bind.is_none() || page.primary_gen != pool_primary_gen {
                    let pv = fx.blur_pool
                        .primary_view()
                        .expect("blur scratch pool primary prepared for blur atlas");
                    page.primary_v_bind = Some(pipelines.bind_blur_input_at(
                        device,
                        "blur atlas red v",
                        pv,
                        &page.pass_uniforms,
                        crate::layer_blur::uniform_slot_offset(3, page.pass_uniform_stride),
                    ));
                    page.primary_gen = pool_primary_gen;
                }
            } else {
                page.primary_v_bind = None;
                page.primary_gen = 0;
            }
            if need_work_h {
                if page.work_h_bind.is_none() || page.work_gen != pool_work_gen {
                    let wv = fx.blur_pool
                        .work_view()
                        .expect("blur scratch pool work prepared for blur atlas");
                    page.work_h_bind = Some(pipelines.bind_blur_input_at(
                        device,
                        "blur atlas red h",
                        wv,
                        &page.pass_uniforms,
                        crate::layer_blur::uniform_slot_offset(2, page.pass_uniform_stride),
                    ));
                    page.work_gen = pool_work_gen;
                }
            } else {
                page.work_h_bind = None;
                page.work_gen = 0;
            }
        }
        scratch.recycle_plan(plan);
        let fx = self.layers.fx.layers_mut().unwrap();
        fx.blur_atlas.scratch = scratch;
        fx.blur_atlas.prev_pool_clobbered = !pool_exclusive;
        #[cfg(any(test, feature = "test-hooks"))]
        fx.watch_peak();
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersBlurAtlasGpuFxExt {
    fn prepare_blur_atlas(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: &[Instance], p3: BlurAtlasPlan, p4: bool);
}