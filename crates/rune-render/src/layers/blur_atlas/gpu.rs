//! GPU texture/buffer preparation, immutable sharp capture cache management (with per-tile
//! incremental `LoadOp::Load` for waking cohort tiles), 0/1/3-pass Direct/Reduced quad & uniform
//! deduplication, and lazy `TileCaptureSlot` projections.

use std::mem::size_of;

use super::super::plan::{Disposition, rect_of};
use super::super::*;
use super::capture::{find_matching_occupied, tiles_overlap};
use super::rebind::scratch_size_fits;
use super::{
    ActiveAtlasTile, BlurAtlasPlan, BlurAtlasQuad, BlurCompositeSource, BlurPassUniform, BlurTier,
    COMPOSITE_MODE_REDUCED, COMPOSITE_MODE_SMALL_2D, CaptureCmd, CapturedTileRecord,
    PageCaptureMode, atlas_page_size, axis_aligned_positive_scale, blur_tier, make_blur_quad_ex,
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

impl Renderer {
    /// Materializes or reuses atlas pages (strict `1.25×` padded-area slack cap), decides per-tile
    /// Pass 0 capture reuse (`Skip` / `Incremental` / `Full`) over an always-immutable sharp
    /// `page.texture`, uploads deduplicated 0/1/3-pass blur & composite quads/uniforms, and
    /// prepares lazy `TileCaptureSlot` projections for non-plain children.
    pub fn prepare_blur_atlas(
        &mut self,
        device: &wgpu::Device,
        staging: &rune_staging::Staging,
        instances: &[Instance],
        plan: BlurAtlasPlan,
        has_own_target_blur: bool,
    ) {
        let layer_fmt = self.layer_format();
        if plan.is_empty()
            || !self.breakers.blur_atlas.working()
            || !self
                .layers
                .blur_atlas
                .has_pipelines_for(layer_fmt, self.format, &self.extra)
        {
            if self.layers.blur_atlas.has_targets() {
                self.layers.blur_atlas.release_targets();
            }
            self.layers.blur_atlas.prev_pool_clobbered = has_own_target_blur;
            return;
        }
        let max_dim = self.max_texture_dim;
        let scratch_pages = plan
            .pages
            .iter()
            .filter(|p| p.direct_extent.is_some() || p.reduced_extent.is_some())
            .count();
        let pool_exclusive = scratch_pages <= 1 && !has_own_target_blur;
        let prev_pool_clobbered = self.layers.blur_atlas.prev_pool_clobbered;

        self.layers.blur_atlas.pages.truncate(plan.pages.len());
        let mut page_reused = vec![false; plan.pages.len()];
        for (page_idx, packed) in plan.pages.iter().enumerate() {
            let need = packed.size;
            let have = self
                .layers
                .blur_atlas
                .pages
                .get(page_idx)
                .filter(|p| p.format == layer_fmt)
                .map(|p| [p.texture.width(), p.texture.height()]);
            let want = atlas_page_size(have, need, packed.reserved_padded_area, max_dim);
            if have == Some(want) {
                let p = &mut self.layers.blur_atlas.pages[page_idx];
                p.depth = packed.depth;
                p.active_size = need;
                page_reused[page_idx] = true;
            } else {
                let new_page = self.make_atlas_page(
                    device,
                    packed.depth,
                    want,
                    need,
                    layer_fmt,
                    packed.tiles.len().max(packed.cohort_slots.len()),
                );
                if page_idx < self.layers.blur_atlas.pages.len() {
                    self.layers.blur_atlas.pages[page_idx] = new_page;
                } else {
                    self.layers.blur_atlas.pages.push(new_page);
                }
            }
        }
        self.layers.blur_atlas.active_pages = plan.pages.len();
        self.layers.blur_atlas.layer_map.clear();
        self.layers.blur_atlas.layer_map.resize(self.layers.plan.len(), None);

        let ctx = self.descriptor_ctx(staging);
        self.layers.encode_tracker.prune_finished();
        let unsubmitted_flush = self
            .uploads
            .unsubmitted_flush
            .load(std::sync::atomic::Ordering::Acquire);
        let fade_stops = [
            crate::damaged::f32_bits(self.fade_stops[0]),
            crate::damaged::f32_bits(self.fade_stops[1]),
        ];

        let mut inner_sigs: Vec<Option<(u64, u64)>> = vec![None; self.layers.plan.len()];
        let mut capture_inst_scratch: Vec<Instance> = Vec::new();
        let mut nested_quad_scratch: Vec<Instance> = Vec::new();
        let mut capture_cmd_scratch: Vec<CaptureCmd> = Vec::new();
        let mut direct_scratch: Vec<BlurAtlasQuad> = Vec::new();
        let mut red_pre: Vec<BlurAtlasQuad> = Vec::new();
        let mut red_h: Vec<BlurAtlasQuad> = Vec::new();
        let mut red_v: Vec<BlurAtlasQuad> = Vec::new();
        let mut comp_scratch: Vec<Instance> = Vec::new();
        let mut active_tiles: Vec<ActiveAtlasTile> = Vec::new();

        for (page_idx, packed) in plan.pages.iter().enumerate() {
            let page_w = packed.size[0] as f32;
            let page_h = packed.size[1] as f32;
            let page_slab_idx = self.layers.blur_atlas.pages[page_idx]
                .capture
                .slab_slot
                .index();
            self.layers.slabs.write_projection_cached(
                page_slab_idx,
                [0.0, 0.0, page_w, page_h],
                ctx,
                &mut self.layers.descriptor_commit,
            );
            let proj_submitted =
                page_reused[page_idx] && self.layers.slabs.projection_is_submitted(page_slab_idx, ctx);

            // Step 1: Compute per-tile static capture sigs (page.texture is ALWAYS immutable).
            let mut tile_sigs = Vec::with_capacity(packed.tiles.len());
            let mut page_image_mask = 0u64;
            for tile in &packed.tiles {
                let (csig, imask, needs_slot) = self.compute_tile_capture_sig(
                    tile.layer_index,
                    tile.capture_rect,
                    instances,
                    &inner_sigs,
                );
                page_image_mask |= imask;
                tile_sigs.push((csig, imask, needs_slot));
            }

            let base_sync_ok = page_reused[page_idx]
                && proj_submitted
                && self.layers.blur_atlas.pages[page_idx].capture_valid
                && self.layers.blur_atlas.pages[page_idx].rendered_fade_stops == fade_stops
                && self.layers.blur_atlas.pages[page_idx].encode_sync.is_confirmed()
                && !unsubmitted_flush
                && !ctx.device_lost
                && self.layers.blur_atlas.pages[page_idx].encoded_lost_gen == ctx.lost_gen
                && self.layers.blur_atlas.pages[page_idx].encoded_error_gen == ctx.error_gen;

            let mut tile_dirty = vec![true; packed.tiles.len()];
            let capture_mode = if base_sync_ok {
                let occupied = &self.layers.blur_atlas.pages[page_idx].occupied_tiles;
                let mut any_dirty = false;
                let mut need_full = false;
                for (si, tile) in packed.tiles.iter().enumerate() {
                    let (csig, _, _) = tile_sigs[si];
                    if find_matching_occupied(occupied, tile.atlas_pos, tile.size, tile.capture_rect, csig) {
                        tile_dirty[si] = false;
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
                    tile_dirty.fill(true);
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
            self.layers.blur_atlas.pages[page_idx]
                .tile_slots
                .resize_with(packed.tiles.len(), || None);
            for (si, tile) in packed.tiles.iter().enumerate() {
                if tile_sigs[si].2 {
                    if self.layers.blur_atlas.pages[page_idx].tile_slots[si].is_none() {
                        let ts = self.make_tile_capture_slot(device);
                        self.layers.blur_atlas.pages[page_idx].tile_slots[si] = Some(ts);
                    }
                    let slot_idx = self.layers.blur_atlas.pages[page_idx].tile_slots[si]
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
                    self.layers.slabs.write_projection_cached(
                        slot_idx,
                        proj,
                        ctx,
                        &mut self.layers.descriptor_commit,
                    );
                } else {
                    self.layers.blur_atlas.pages[page_idx].tile_slots[si] = None;
                }
            }

            let mut red_rect_by_slot: Vec<Option<[f32; 4]>> = vec![None; packed.tiles.len()];
            for &(tile_slot, red_pos, red_size) in &packed.reduced_tiles {
                red_rect_by_slot[tile_slot] = Some([
                    red_pos[0] as f32,
                    red_pos[1] as f32,
                    red_size[0] as f32,
                    red_size[1] as f32,
                ]);
            }

            capture_inst_scratch.clear();
            nested_quad_scratch.clear();
            capture_cmd_scratch.clear();
            direct_scratch.clear();
            red_pre.clear();
            red_h.clear();
            red_v.clear();
            comp_scratch.clear();
            active_tiles.clear();

            let mut cur_bind = BatchBind::Image(0);
            for (slot_idx, tile) in packed.tiles.iter().enumerate() {
                let l = self.layers.plan[tile.layer_index];
                let resting_rect = match self.layers.planner.dispositions[tile.layer_index] {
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
                    direct_scratch.push(make_blur_quad_ex(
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
                        quad.uv = red_rect_by_slot[slot_idx].unwrap_or(sub_src_rect);
                        quad.params[2] = 0.0;
                        quad.params[3] = COMPOSITE_MODE_REDUCED;
                        BlurCompositeSource::ReducedOut
                    }
                };
                comp_scratch.push(quad);
                let (csig, _, _) = tile_sigs[slot_idx];
                let (mut oh1, mut oh2) = csig;
                crate::damaged::mix_words(
                    &mut oh1,
                    &mut oh2,
                    &[
                        crate::damaged::f32_bits(l.blur),
                        crate::damaged::f32_bits(l.opacity),
                    ],
                );
                inner_sigs[tile.layer_index] = Some((oh1, oh2));

                active_tiles.push(ActiveAtlasTile {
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

                if tile_dirty[slot_idx] {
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
                        &mut capture_inst_scratch,
                        &mut nested_quad_scratch,
                        &mut capture_cmd_scratch,
                    );
                } else {
                    self.mark_skipped_tile_descendants(tile.layer_index);
                }
                self.layers.blur_atlas.layer_map[tile.layer_index] =
                    Some((page_idx as u16, slot_idx as u32));
            }

            for &(tile_slot, red_pos, red_size) in &packed.reduced_tiles {
                let tile = packed.tiles[tile_slot];
                let l = self.layers.plan[tile.layer_index];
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
                red_pre.push(p);
                red_h.push(h);
                red_v.push(v);
            }

            let pool_primary_gen = self.layers.blur_pool.primary_gen();
            let pool_work_gen = self.layers.blur_pool.work_gen();
            let new_direct_extent = packed.direct_extent.unwrap_or([0, 0]);
            let new_reduced_extent = packed.reduced_extent.unwrap_or([0, 0]);
            let tier_mask = u8::from(!direct_scratch.is_empty())
                | (u8::from(!red_pre.is_empty()) << 1);

            // Ensure dedicated output scratch textures ONLY when `!pool_exclusive` so `page.view`
            // stays 100% immutable without multi-page `ScratchPool` clobbering.
            let mut scratch_reallocated = false;
            if !pool_exclusive && !direct_scratch.is_empty() {
                let fits = self.layers.blur_atlas.pages[page_idx]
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
                    let sgen = self.layers.blur_atlas.alloc_scratch_gen();
                    let page = &mut self.layers.blur_atlas.pages[page_idx];
                    page.direct_scratch = Some(tex);
                    page.direct_scratch_gen = sgen;
                    self.layers.allocations += 1;
                    scratch_reallocated = true;
                }
            } else {
                let page = &mut self.layers.blur_atlas.pages[page_idx];
                if page.direct_scratch.take().is_some() {
                    page.direct_scratch_gen = 0;
                    scratch_reallocated = true;
                }
            }
            if !pool_exclusive && !red_pre.is_empty() {
                let fits = self.layers.blur_atlas.pages[page_idx]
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
                    let sgen = self.layers.blur_atlas.alloc_scratch_gen();
                    let pipelines = self
                        .layers
                        .blur_atlas
                        .pipelines
                        .as_ref()
                        .expect("breaker-validated blur atlas pipelines");
                    let page = &mut self.layers.blur_atlas.pages[page_idx];
                    let bind = pipelines.bind_blur_input(
                        device,
                        "blur atlas red h dedicated",
                        &tex.1,
                        &page.pass_uniforms[2],
                    );
                    page.reduced_scratch = Some(tex);
                    page.reduced_scratch_bind = Some(bind);
                    page.reduced_scratch_gen = sgen;
                    self.layers.allocations += 1;
                    scratch_reallocated = true;
                }
            } else {
                let page = &mut self.layers.blur_atlas.pages[page_idx];
                if page.reduced_scratch.take().is_some() {
                    page.reduced_scratch_bind = None;
                    page.reduced_scratch_gen = 0;
                    scratch_reallocated = true;
                }
            }

            let page = &mut self.layers.blur_atlas.pages[page_idx];
            let switched_mode = page.pool_exclusive != pool_exclusive;
            let direct_same = quads_bytes_eq(&page.last_direct_quads, &direct_scratch)
                && page.last_direct_extent == new_direct_extent
                && (page.last_tier_mask & 1) == (tier_mask & 1);
            let mut reduced_all = Vec::with_capacity(red_pre.len() * 3);
            reduced_all.extend_from_slice(&red_pre);
            reduced_all.extend_from_slice(&red_h);
            reduced_all.extend_from_slice(&red_v);
            let reduced_same = quads_bytes_eq(&page.last_reduced_quads, &reduced_all)
                && page.last_reduced_extent == new_reduced_extent
                && (page.last_tier_mask & 2) == (tier_mask & 2);
            let outputs_intact = if pool_exclusive {
                !prev_pool_clobbered
                    && (direct_scratch.is_empty()
                        || (page.direct_comp_uses_pool && page.direct_comp_gen == pool_primary_gen))
                    && (red_pre.is_empty()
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
            page.tiles.extend_from_slice(&active_tiles);
            page.capture_cmds.clear();
            page.capture_cmds.extend_from_slice(&capture_cmd_scratch);
            page.cohort_layout.clone_from(&packed.cohort_slots);
            page.direct_extent = new_direct_extent;
            page.direct_count = direct_scratch.len() as u32;
            page.reduced_extent = new_reduced_extent;
            page.reduced_count = red_pre.len() as u32;

            if !instances_bytes_eq(&page.last_composite_quads, &comp_scratch) {
                if comp_scratch.len() > page.composite_quads_cap {
                    let next_cap = comp_scratch.len().next_power_of_two();
                    page.composite_quads = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("blur atlas composite quads"),
                        size: (next_cap * size_of::<Instance>()) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }).into();
                    page.composite_quads_cap = next_cap;
                }
                if !comp_scratch.is_empty() {
                    staging.write_buffer(&page.composite_quads, 0, bytemuck::cast_slice(&comp_scratch));
                }
                page.last_composite_quads.clear();
                page.last_composite_quads.extend_from_slice(&comp_scratch);
            }

            if capture_mode != PageCaptureMode::Skip {
                if capture_mode == PageCaptureMode::Full {
                    page.occupied_tiles.clear();
                }
                for (si, tile) in packed.tiles.iter().enumerate() {
                    if tile_dirty[si] {
                        let (csig, imask, _) = tile_sigs[si];
                        page.occupied_tiles.push(CapturedTileRecord {
                            atlas_pos: tile.atlas_pos,
                            size: tile.size,
                            captured_rect: tile.capture_rect,
                            capture_sig: csig,
                            image_mask: imask,
                        });
                    }
                }
                if capture_inst_scratch.len() > page.capture_instances_cap {
                    let next_cap = capture_inst_scratch.len().next_power_of_two();
                    page.capture_instances = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("blur atlas capture instances"),
                        size: (next_cap * size_of::<Instance>()) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }).into();
                    page.capture_instances_cap = next_cap;
                }
                if !capture_inst_scratch.is_empty() {
                    staging.write_buffer(
                        &page.capture_instances,
                        0,
                        bytemuck::cast_slice(&capture_inst_scratch),
                    );
                }
                if nested_quad_scratch.len() > page.nested_quads_cap {
                    let next_cap = nested_quad_scratch.len().next_power_of_two();
                    page.nested_quads = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("blur atlas nested quads"),
                        size: (next_cap * size_of::<Instance>()) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }).into();
                    page.nested_quads_cap = next_cap;
                }
                if !nested_quad_scratch.is_empty() {
                    staging.write_buffer(
                        &page.nested_quads,
                        0,
                        bytemuck::cast_slice(&nested_quad_scratch),
                    );
                }
            }

            // `page.texture` is 100% immutable across every blur tier and configuration!
            page.capture_valid = true;
            page.rendered_fade_stops = fade_stops;
            page.rendered_image_mask = page_image_mask;

            let will_encode_blur = !can_skip_blur && (page.direct_count > 0 || page.reduced_count > 0);
            if capture_mode != PageCaptureMode::Skip || will_encode_blur {
                page.encoded_lost_gen = ctx.lost_gen;
                page.encoded_error_gen = ctx.error_gen;
                page.encode_sync.invalidate();
            }

            // Upload Direct-H quad + uniform only when changed (always 1 pass!).
            let mut added_writes = 0usize;
            if !direct_scratch.is_empty() && !direct_same {
                if direct_scratch.len() > page.direct_quads_cap {
                    let next_cap = direct_scratch.len().next_power_of_two();
                    page.direct_quads = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("blur atlas direct quads"),
                        size: (next_cap * size_of::<BlurAtlasQuad>()) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }).into();
                    page.direct_quads_cap = next_cap;
                }
                staging.write_buffer(&page.direct_quads, 0, bytemuck::cast_slice(&direct_scratch));
                let dh = BlurPassUniform {
                    config: [page.direct_extent[0] as f32, page.direct_extent[1] as f32, 0.0, 0.0],
                };
                staging.write_buffer(&page.pass_uniforms[0], 0, bytemuck::bytes_of(&dh));
                added_writes += 1;
            }
            page.last_direct_quads.clear();
            page.last_direct_quads.extend_from_slice(&direct_scratch);
            page.last_direct_extent = new_direct_extent;

            // Upload Reduced Pre/H/V quads + uniforms only when changed (always 3 passes!).
            if !red_pre.is_empty() && !reduced_same {
                let total_red = reduced_all.len();
                if total_red > page.reduced_quads_cap {
                    let next_cap = total_red.next_power_of_two();
                    page.reduced_quads = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("blur atlas reduced quads"),
                        size: (next_cap * size_of::<BlurAtlasQuad>()) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }).into();
                    page.reduced_quads_cap = next_cap;
                }
                staging.write_buffer(&page.reduced_quads, 0, bytemuck::cast_slice(&reduced_all));
                let rw = page.reduced_extent[0] as f32;
                let rh = page.reduced_extent[1] as f32;
                let u_pre = BlurPassUniform { config: [rw, rh, 2.0, 0.0] };
                let u_rh = BlurPassUniform { config: [rw, rh, 0.0, 0.0] };
                let u_rv = BlurPassUniform { config: [rw, rh, 1.0, 0.0] };
                staging.write_buffer(&page.pass_uniforms[1], 0, bytemuck::bytes_of(&u_pre));
                staging.write_buffer(&page.pass_uniforms[2], 0, bytemuck::bytes_of(&u_rh));
                staging.write_buffer(&page.pass_uniforms[3], 0, bytemuck::bytes_of(&u_rv));
                added_writes += 3;
            }
            page.last_reduced_quads.clear();
            page.last_reduced_quads.extend_from_slice(&reduced_all);
            page.last_reduced_extent = new_reduced_extent;
            page.last_tier_mask = tier_mask;
            let need_primary_v = page.reduced_count > 0;
            let need_work_h = pool_exclusive && page.reduced_count > 0;

            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.layers.blur_atlas.uniform_writes += added_writes;
            }
            let _ = added_writes;

            let pipelines = self
                .layers
                .blur_atlas
                .pipelines
                .as_ref()
                .expect("breaker-validated blur atlas pipelines");
            let page = &mut self.layers.blur_atlas.pages[page_idx];
            if need_primary_v {
                if page.primary_v_bind.is_none() || page.primary_gen != pool_primary_gen {
                    let pv = self
                        .layers
                        .blur_pool
                        .primary_view()
                        .expect("blur scratch pool primary prepared for blur atlas");
                    page.primary_v_bind = Some(pipelines.bind_blur_input(
                        device,
                        "blur atlas red v",
                        pv,
                        &page.pass_uniforms[3],
                    ));
                    page.primary_gen = pool_primary_gen;
                }
            } else {
                page.primary_v_bind = None;
                page.primary_gen = 0;
            }
            if need_work_h {
                if page.work_h_bind.is_none() || page.work_gen != pool_work_gen {
                    let wv = self
                        .layers
                        .blur_pool
                        .work_view()
                        .expect("blur scratch pool work prepared for blur atlas");
                    page.work_h_bind = Some(pipelines.bind_blur_input(
                        device,
                        "blur atlas red h",
                        wv,
                        &page.pass_uniforms[2],
                    ));
                    page.work_gen = pool_work_gen;
                }
            } else {
                page.work_h_bind = None;
                page.work_gen = 0;
            }
        }
        self.layers.blur_atlas.prev_pool_clobbered = !pool_exclusive;
        #[cfg(any(test, feature = "test-hooks"))]
        self.layers.watch_peak();
    }
}