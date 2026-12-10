//! GPU planning, target materialization, LRU trimming, drawing, and residency sync for tiled
//! `El::cache` layers.

use std::collections::HashMap;
use std::ops::Range;

use super::super::plan::{Disposition, Layer, Planned, bucket_of, is_scissor_clip, rect_of};
use super::super::{Layers, MAX_RETAINED_TARGETS, Target, slab};
use crate::render::{BatchBind, Blend, Instance, LayerSpec, NO_CLIP, Renderer};
use super::{
    ActiveTile, ActiveTiledLayer, MAX_VISIBLE_TILES_PER_LAYER, ResidentTileEntry, RetainedTile,
    RetainedTileInfo, TileAdmission, TileGrid, TileKey, TilePlacement, TiledCandidate,
    TiledFramePlan, evaluate_tile_admission, has_visible_in_range, pack_tile_coord, push_run_index,
    visit_dirty_tile_instances,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetainedPick {
    Mono(usize),
    Tiled(usize),
}

fn pick_oldest_retained(mono: &[Target], tiled: &[RetainedTile]) -> Option<RetainedPick> {
    let m = mono.iter().enumerate().min_by_key(|(_, t)| t.last_used).map(|(i, t)| (t.last_used, i));
    let k = tiled.iter().enumerate().min_by_key(|(_, r)| r.target.last_used).map(|(i, r)| (r.target.last_used, i));
    match (m, k) {
        (Some((mu, mi)), Some((tu, ti))) => {
            if mu <= tu { Some(RetainedPick::Mono(mi)) } else { Some(RetainedPick::Tiled(ti)) }
        }
        (Some((_, mi)), None) => Some(RetainedPick::Mono(mi)),
        (None, Some((_, ti))) => Some(RetainedPick::Tiled(ti)),
        (None, None) => None,
    }
}

pub(super) fn scope_is_tileable(
    index: usize,
    plan: &[Layer],
    effects: &[(u32, Instance)],
    surfaces: Option<&crate::native_surface::SurfaceRenderer>,
) -> bool {
    let l = &plan[index];
    let first_eff = effects.partition_point(|&(at, _)| at <= l.begin);
    if effects.get(first_eff).is_some_and(|&(at, _)| at < l.end) {
        return false;
    }
    if let Some(s) = surfaces {
        for k in 0..s.len() {
            let before = s.before_instance(k);
            if before > l.begin && before <= l.end {
                return false;
            }
        }
    }
    for c in &plan[index + 1..] {
        if c.begin > l.end {
            break;
        }
        if c.end >= l.end {
            return false;
        }
        if c.planned == Planned::Hidden {
            continue;
        }
        let inline_only = c.cache.is_none()
            && c.shader.is_none()
            && c.mask.is_none()
            && c.motion_blur.is_none()
            && c.scroll_fade_blur.is_none()
            && c.opacity == 1.0
            && c.blend == Blend::SourceOver
            && c.blend_mode.is_normal()
            && c.blur == 0.0
            && c.fade[3] == 0
            && is_scissor_clip(c.clip, c.fade)
            && c.turn.is_none()
            && c.hole[3] == 0.0;
        if !inline_only {
            return false;
        }
    }
    true
}

fn take_exact_bucket(pool: &mut Vec<Target>, bucket: [u32; 2]) -> Option<Target> {
    let pos = pool
        .iter()
        .position(|t| t.texture.width() == bucket[0] && t.texture.height() == bucket[1])?;
    Some(pool.swap_remove(pos))
}

fn has_tiled_ancestor(mut parent: Option<usize>, plan: &[Layer], accepted: &[TiledCandidate]) -> bool {
    while let Some(p) = parent {
        if accepted.iter().any(|c| c.layer_index == p) {
            return true;
        }
        parent = plan[p].parent;
    }
    false
}

fn trim_retained_inner(
    layers: &mut Layers,
    active_bytes: u64,
    active_count: usize,
    mut recycled: Option<&mut Vec<Target>>,
) {
    let available = layers.cache_budget.saturating_sub(active_bytes);
    let max_kept = MAX_RETAINED_TARGETS.saturating_sub(active_count);
    let mut mono_bytes: u64 = layers.retained.iter().map(Renderer::target_bytes).sum();
    let mut tiled_bytes: u64 = layers
        .tiled
        .retained
        .iter()
        .map(|rt| Renderer::target_bytes(&rt.target))
        .sum();
    while mono_bytes.saturating_add(tiled_bytes) > available
        || layers.retained.len() + layers.tiled.retained.len() > max_kept
    {
        match pick_oldest_retained(&layers.retained, &layers.tiled.retained) {
            Some(RetainedPick::Mono(i)) => {
                let evicted = layers.retained.swap_remove(i);
                mono_bytes = mono_bytes.saturating_sub(Renderer::target_bytes(&evicted));
            }
            Some(RetainedPick::Tiled(i)) => {
                let mut evicted = layers.tiled.retained.swap_remove(i).target;
                tiled_bytes = tiled_bytes.saturating_sub(Renderer::target_bytes(&evicted));
                if let Some(pool) = recycled.as_deref_mut() {
                    evicted.recycle();
                    pool.push(evicted);
                }
            }
            None => break,
        }
    }
}

impl Layers {
    /// Drops any retained tiles belonging to a `node` that is now backed monolithically.
    pub(in crate::render::layers) fn drop_tiled_for_monolithic(&mut self, spare_cap: u64) {
        if self.tiled.retained.is_empty() {
            return;
        }
        let mut idx = 0;
        while idx < self.tiled.retained.len() {
            let node = self.tiled.retained[idx].key.node;
            let is_mono = self
                .targets
                .iter()
                .flatten()
                .any(|t| t.cache.is_some_and(|(n, _)| n == node));
            if is_mono {
                let evicted = self.tiled.retained.swap_remove(idx).target;
                self.park(evicted, spare_cap);
            } else {
                idx += 1;
            }
        }
    }

    /// Trims both monolithic and tiled retained caches jointly by LRU `last_used` after active
    /// targets for the current frame are settled.
    pub(in crate::render::layers) fn trim_combined_retained(&mut self) {
        if self.tiled.retained.is_empty() && self.tiled.active.is_empty() {
            return;
        }
        let mut active_bytes = 0u64;
        let mut active_count = 0usize;
        for t in self.targets.iter().flatten() {
            if t.cache.is_some() {
                active_bytes = active_bytes.saturating_add(Renderer::target_bytes(t));
                active_count += 1;
            }
        }
        let (tb, tc) = self.tiled.active_bytes_and_count();
        self.trim_retained_with_count(active_bytes.saturating_add(tb), active_count + tc);
    }

    /// Drops the oldest entries across `self.retained` and `self.tiled.retained` until both the
    /// remaining byte budget and `MAX_RETAINED_TARGETS` hold them.
    pub(in crate::render::layers) fn trim_retained_with_count(&mut self, active_bytes: u64, active_count: usize) {
        trim_retained_inner(self, active_bytes, active_count, None);
    }

    #[cfg(any(target_os = "linux", target_os = "windows", test))]
    pub(in crate::render::layers) fn clear_tiled_cache_tags(&mut self, spare_cap: u64) {
        self.tiled.by_layer.clear();
        for layer in std::mem::take(&mut self.tiled.active) {
            for tile in layer.tiles {
                self.park(tile.target, spare_cap);
            }
        }
        for rt in std::mem::take(&mut self.tiled.retained) {
            self.park(rt.target, spare_cap);
        }
    }
}

impl Renderer {
    /// Selects oversized `El::cache` layers eligible for tiled backing this frame.
    /// Zero allocations on the common path when no layer exceeds `max_dim`.
    pub(in crate::render::layers) fn plan_tiled_layers(&self, isolate: bool, max_dim: u32, bpp: u64) -> TiledFramePlan {
        let mut out = TiledFramePlan::default();
        if !isolate {
            return out;
        }
        let Some(tile_size) = TileGrid::effective_tile_size(max_dim) else {
            return out;
        };
        let has_oversized = self.layers.plan.iter().any(|l| {
            if l.planned != Planned::Inline || l.cache.is_none() {
                return false;
            }
            let (bucket, w, h) = bucket_of(rect_of(l.edges));
            w > 0 && h > 0 && (bucket[0] > max_dim || bucket[1] > max_dim)
        });
        if !has_oversized {
            return out;
        }
        let budget = self.layers.cache_budget;
        // Reserve capacity for resident monolithic hits first so existing onscreen caches never thrash.
        let mut used_bytes = 0u64;
        let mut used_count = 0usize;
        for l in &self.layers.plan {
            let r = rect_of(l.edges);
            if r[2] == 0.0 || r[3] == 0.0 || l.planned != Planned::Inline {
                continue;
            }
            let Some(key) = l.cache else { continue };
            if let Some(t) = self.layers.retained.iter().find(|t| t.cache == Some(key)) {
                let tb = Self::target_bytes(t);
                if used_bytes.saturating_add(tb) <= budget && used_count < MAX_RETAINED_TARGETS {
                    used_bytes += tb;
                    used_count += 1;
                }
            }
        }
        let retained_info: Vec<RetainedTileInfo> = self
            .layers
            .tiled
            .retained
            .iter()
            .map(|rt| RetainedTileInfo {
                key: rt.key,
                tile_size: rt.tile_size,
                layer_size: rt.layer_size,
                content_size: [rt.target.content_size[0] as u32, rt.target.content_size[1] as u32],
                bytes: Self::target_bytes(&rt.target),
            })
            .collect();
        for (index, l) in self.layers.plan.iter().enumerate() {
            if l.planned != Planned::Inline {
                continue;
            }
            let Some((node, sig)) = l.cache else { continue };
            let (bucket, w, h) = bucket_of(rect_of(l.edges));
            if w == 0 || h == 0 || (bucket[0] <= max_dim && bucket[1] <= max_dim) {
                continue;
            }
            if out.accepted.iter().any(|c| c.node == node) {
                continue;
            }
            let plain = l.blur == 0.0
                && l.shader.is_none()
                && l.mask.is_none()
                && l.motion_blur.is_none()
                && l.scroll_fade_blur.is_none()
                && l.turn.is_none()
                && !l.free
                && l.blend == Blend::SourceOver
                && l.blend_mode.is_normal();
            let grid = if plain
                && !has_tiled_ancestor(l.parent, &self.layers.plan, &out.accepted)
                && scope_is_tileable(index, &self.layers.plan, &self.effects, self.surfaces.as_ref())
            {
                TileGrid::compute(l.edges, l.vis, tile_size)
            } else {
                None
            };
            let Some(grid) = grid else {
                out.rejected_nodes.push(node);
                continue;
            };
            let has_contents = l.begin + 1 < l.end;
            let rem_bytes = budget.saturating_sub(used_bytes);
            let rem_targets = MAX_RETAINED_TARGETS.saturating_sub(used_count);
            match evaluate_tile_admission(node, sig, &grid, has_contents, bpp, &retained_info, rem_bytes, rem_targets) {
                TileAdmission::Admit { bytes, target_count, complete, .. } => {
                    used_bytes = used_bytes.saturating_add(bytes);
                    used_count = used_count.saturating_add(target_count);
                    out.reserved_bytes = out.reserved_bytes.saturating_add(bytes.min(rem_bytes));
                    out.accepted.push(TiledCandidate { layer_index: index, node, sig, grid, has_contents, complete });
                }
                TileAdmission::Fallback => out.rejected_nodes.push(node),
            }
        }
        out
    }

    /// Materializes accepted tiled layers in two passes (claim all hits first, then evict LRU once
    /// and recycle/allocate exact-bucket targets) so one layer can never evict another's warm hit.
    pub(in crate::render::layers) fn commit_tiled_layers(
        &mut self,
        device: &wgpu::Device,
        staging: &rune_staging::Staging,
        instances: &[Instance],
        tiled_plan: TiledFramePlan,
        spare_cap: u64,
    ) {
        if tiled_plan.accepted.is_empty() && tiled_plan.rejected_nodes.is_empty() {
            return;
        }
        let mut recycled: Vec<Target> = Vec::new();
        for node in tiled_plan.rejected_nodes {
            drain_retained_matching(&mut self.layers.tiled.retained, |rt| rt.key.node == node, &mut recycled);
        }
        if !tiled_plan.accepted.is_empty() {
            self.layers.tiled.by_layer.clear();
            self.layers.tiled.by_layer.resize(self.layers.plan.len(), None);
        }
        let stamp = self.layers.frame_stamp;
        let ctx = self.descriptor_ctx(staging);
        let bpp = u64::from(self.layer_format().block_copy_size(None).unwrap());
        for cand in &tiled_plan.accepted {
            drain_retained_matching(
                &mut self.layers.tiled.retained,
                |rt| {
                    rt.key.node == cand.node
                        && (rt.key.sig != cand.sig
                            || rt.tile_size != cand.grid.tile_size
                            || rt.layer_size != cand.grid.layer_size)
                },
                &mut recycled,
            );
        }
        let mut mono_active_bytes = 0u64;
        let mut mono_active_count = 0usize;
        for t in self.layers.targets.iter().flatten() {
            if t.cache.is_some() {
                mono_active_bytes = mono_active_bytes.saturating_add(Self::target_bytes(t));
                mono_active_count += 1;
            }
        }
        struct StagedTiled {
            cand: TiledCandidate,
            tiles: Vec<ActiveTile>,
            missing: Vec<TilePlacement>,
        }
        let mut staged: Vec<StagedTiled> = Vec::with_capacity(tiled_plan.accepted.len());
        let mut total_hit_bytes = 0u64;
        let mut total_hit_count = 0usize;
        let mut total_missing_bytes = 0u64;
        let mut total_missing_count = 0usize;
        for cand in tiled_plan.accepted {
            let idx = cand.layer_index;
            self.layers.plan[idx].planned = Planned::Inline;
            let vis = self.layers.plan[idx].vis;
            self.layers.planner.dispositions[idx] = Disposition::Tiled { rect: rect_of(vis) };
            let mut tiles: Vec<ActiveTile> = Vec::with_capacity(cand.grid.visible_count());
            let mut missing: Vec<TilePlacement> = Vec::new();
            for tp in cand.grid.visible_tiles() {
                let key = TileKey { node: cand.node, sig: cand.sig, col: tp.col, row: tp.row };
                let want = [tp.rect[2], tp.rect[3]];
                let hit = self
                    .layers
                    .tiled
                    .retained
                    .iter()
                    .position(|rt| {
                        rt.key == key
                            && rt.tile_size == cand.grid.tile_size
                            && rt.layer_size == cand.grid.layer_size
                            && rt.target.content_size == want
                    });
                if let Some(pos) = hit {
                    let mut t = self.layers.tiled.retained.swap_remove(pos).target;
                    self.rebind_if_stale(device, &mut t);
                    t.cache = Some((cand.node, cand.sig));
                    t.last_used = stamp;
                    total_hit_bytes = total_hit_bytes.saturating_add(Self::target_bytes(&t));
                    total_hit_count += 1;
                    tiles.push(ActiveTile { key, rect: tp.rect, needs_render: false, visible_runs: Vec::new(), target: t });
                } else if cand.has_contents {
                    total_missing_bytes = total_missing_bytes
                        .saturating_add(u64::from(tp.bucket[0]) * u64::from(tp.bucket[1]) * bpp);
                    total_missing_count += 1;
                    missing.push(tp);
                }
            }
            staged.push(StagedTiled { cand, tiles, missing });
        }
        if total_missing_count > 0 {
            let need_bytes = mono_active_bytes
                .saturating_add(total_hit_bytes)
                .saturating_add(total_missing_bytes);
            let need_count = mono_active_count + total_hit_count + total_missing_count;
            trim_retained_inner(&mut self.layers, need_bytes, need_count, Some(&mut recycled));
        }
        let mut staged_iter = staged.into_iter();
        while let Some(mut cur) = staged_iter.next() {
            let TiledCandidate { layer_index: idx, node, sig, grid, complete, .. } = cur.cand;
            for (mi, tp) in cur.missing.iter().enumerate() {
                let key = TileKey { node, sig, col: tp.col, row: tp.row };
                let mut t = if let Some(mut r) = take_exact_bucket(&mut recycled, tp.bucket) {
                    self.layers.slabs.reset_slot(r.slab_slot.index());
                    self.rebind_if_stale(device, &mut r);
                    r
                } else if let Some(mut s) = take_exact_bucket(&mut self.layers.spare, tp.bucket) {
                    self.layers.slabs.reset_slot(s.slab_slot.index());
                    self.rebind_if_stale(device, &mut s);
                    s
                } else {
                    let rest_self = &cur.missing[mi + 1..];
                    let rest_layers = staged_iter.as_slice();
                    recycled.retain(|r| {
                        let sz = [r.texture.width(), r.texture.height()];
                        rest_self.iter().any(|m| m.bucket == sz)
                            || rest_layers.iter().any(|o| o.missing.iter().any(|m| m.bucket == sz))
                    });
                    self.make_target(device, tp.bucket)
                };
                t.blur = None;
                t.shader = None;
                t.cache = Some((node, sig));
                t.last_used = stamp;
                t.content_size = [tp.rect[2], tp.rect[3]];
                self.layers.slabs.write_projection_cached(t.slab_slot.index(), tp.rect, ctx, &mut self.layers.descriptor_commit);
                cur.tiles.push(ActiveTile { key, rect: tp.rect, needs_render: true, visible_runs: Vec::new(), target: t });
            }
            cur.tiles.sort_unstable_by_key(|t| pack_tile_coord(t.key.col, t.key.row));
            if !cur.missing.is_empty() {
                #[cfg(test)]
                let skip_cull = self.layers.tiled.disable_spatial_cull;
                #[cfg(not(test))]
                let skip_cull = false;
                if skip_cull {
                    let l = self.layers.plan[idx];
                    let full = l.begin.saturating_add(1)..l.end.min(instances.len() as u32);
                    if !full.is_empty() {
                        for tile in &mut cur.tiles {
                            if tile.needs_render {
                                tile.visible_runs.push(full.clone());
                            }
                        }
                    }
                } else {
                    let mut dirty_coords = [(0u32, 0u32); MAX_VISIBLE_TILES_PER_LAYER];
                    let mut dirty_slots = [0usize; MAX_VISIBLE_TILES_PER_LAYER];
                    let mut dirty_len = 0usize;
                    for (slot, tile) in cur.tiles.iter().enumerate() {
                        if tile.needs_render && dirty_len < MAX_VISIBLE_TILES_PER_LAYER {
                            dirty_coords[dirty_len] = (tile.key.col, tile.key.row);
                            dirty_slots[dirty_len] = slot;
                            dirty_len += 1;
                        }
                    }
                    if dirty_len > 0 {
                        visit_dirty_tile_instances(
                            instances,
                            &self.layers.plan,
                            idx,
                            &grid,
                            &dirty_coords[..dirty_len],
                            |dirty_idx, inst_idx| {
                                push_run_index(&mut cur.tiles[dirty_slots[dirty_idx]].visible_runs, inst_idx);
                            },
                        );
                    }
                }
            }
            let l = self.layers.plan[idx];
            for tile in &cur.tiles {
                let mut quad = Instance::begin_layer(
                    tile.rect,
                    l.clip,
                    LayerSpec { opacity: l.opacity, blend: l.blend, ..Default::default() },
                );
                quad.fade = l.fade;
                self.layers.slabs.write_quad_cached(tile.target.slab_slot.index(), &quad, ctx, &mut self.layers.descriptor_commit);
            }
            let active_slot = self.layers.tiled.active.len();
            self.layers.tiled.by_layer[idx] = Some(active_slot);
            self.layers.tiled.active.push(ActiveTiledLayer {
                layer_index: idx,
                node,
                sig,
                tile_size: grid.tile_size,
                layer_size: grid.layer_size,
                complete,
                tiles: cur.tiles,
            });
            #[cfg(test)]
            self.layers.watch_peak();
        }
        for t in recycled {
            self.layers.park(t, spare_cap);
        }
    }

    /// Rebinds each active tile's composite bind group to its nearest materialized parent target.
    pub(in crate::render::layers) fn rebind_tiled_composites(&mut self, device: &wgpu::Device) {
        let slab_gen = self.layers.slabs.generation();
        for active_idx in 0..self.layers.tiled.active.len() {
            let layer_index = self.layers.tiled.active[active_idx].layer_index;
            let parent = self.layer_target(self.layers.plan[layer_index].parent);
            let parent_identity = parent.map(|p| self.layers.targets[p].as_ref().unwrap().identity);
            let tile_count = self.layers.tiled.active[active_idx].tiles.len();
            for tile_idx in 0..tile_count {
                let target = &self.layers.tiled.active[active_idx].tiles[tile_idx].target;
                if target.composite_parent == parent_identity
                    && (parent_identity.is_none() || target.composite_slab_gen == slab_gen)
                {
                    continue;
                }
                let composite = {
                    let parent_proj = parent.and_then(|p| {
                        self.layers
                            .slabs
                            .projection_binding(self.layers.targets[p].as_ref().unwrap().slab_slot.index())
                    });
                    let tex = &target.texture;
                    slab::bind_group(
                        device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, tex, &self.image_sampler, parent_proj,
                    )
                };
                let t = &mut self.layers.tiled.active[active_idx].tiles[tile_idx].target;
                t.composite = composite;
                t.composite_parent = parent_identity;
                t.composite_slab_gen = slab_gen;
            }
        }
    }

    /// Draws an instance range inside a single tiled cache target, preserving inline hardware
    /// scissor clips relative to `tile_origin`/`tile_size` and submitting only `visible_runs`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::render::layers) fn draw_tile_range(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        format: wgpu::TextureFormat,
        range: Range<u32>,
        layer_index: usize,
        target: &Target,
        visible_runs: &[Range<u32>],
        tile_origin: [f32; 2],
        tile_size: [u32; 2],
        outer_scissor: Option<[u32; 4]>,
    ) {
        if !has_visible_in_range(visible_runs, &range) {
            return;
        }
        let mut cursor = range.start;
        let plan_start = self.layers.plan.partition_point(|l| l.begin < range.start);
        for l in &self.layers.plan[plan_start..] {
            if l.begin >= range.end {
                break;
            }
            if l.begin < cursor {
                continue;
            }
            self.draw_tile_instances(pass, format, cursor..l.begin, layer_index, target, visible_runs, range.end);
            if l.planned == Planned::Inline && has_visible_in_range(visible_runs, &(l.begin + 1..l.end)) {
                if l.clip != NO_CLIP {
                    let cx0 = l.clip[0].max(tile_origin[0]);
                    let cy0 = l.clip[1].max(tile_origin[1]);
                    let cx1 = l.clip[2].min(tile_origin[0] + tile_size[0] as f32);
                    let cy1 = l.clip[3].min(tile_origin[1] + tile_size[1] as f32);
                    if cx1 > cx0 && cy1 > cy0 {
                        let mut x0 = ((cx0 - tile_origin[0]).floor().clamp(0.0, tile_size[0] as f32)) as u32;
                        let mut y0 = ((cy0 - tile_origin[1]).floor().clamp(0.0, tile_size[1] as f32)) as u32;
                        let mut x1 = ((cx1 - tile_origin[0]).ceil().clamp(0.0, tile_size[0] as f32)) as u32;
                        let mut y1 = ((cy1 - tile_origin[1]).ceil().clamp(0.0, tile_size[1] as f32)) as u32;
                        if let Some([ox, oy, ow, oh]) = outer_scissor {
                            x0 = x0.max(ox);
                            y0 = y0.max(oy);
                            x1 = x1.min(ox + ow);
                            y1 = y1.min(oy + oh);
                        }
                        if x1 > x0 && y1 > y0 {
                            let next = [x0, y0, x1 - x0, y1 - y0];
                            pass.set_scissor_rect(next[0], next[1], next[2], next[3]);
                            self.draw_tile_range(
                                pass, format, l.begin + 1..l.end, layer_index, target, visible_runs,
                                tile_origin, tile_size, Some(next),
                            );
                            match outer_scissor {
                                Some([ox, oy, ow, oh]) => pass.set_scissor_rect(ox, oy, ow, oh),
                                None => pass.set_scissor_rect(0, 0, tile_size[0], tile_size[1]),
                            }
                        }
                    }
                } else {
                    self.draw_tile_range(
                        pass, format, l.begin + 1..l.end, layer_index, target, visible_runs,
                        tile_origin, tile_size, outer_scissor,
                    );
                }
            }
            cursor = l.end + 1;
        }
        self.draw_tile_instances(pass, format, cursor..range.end, layer_index, target, visible_runs, range.end);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_tile_instances(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        format: wgpu::TextureFormat,
        range: Range<u32>,
        layer_index: usize,
        target: &Target,
        visible_runs: &[Range<u32>],
        cull_end: u32,
    ) {
        if range.is_empty() || visible_runs.is_empty() {
            return;
        }
        let run_start = visible_runs.partition_point(|r| r.end <= range.start);
        if visible_runs.get(run_start).is_none_or(|r| r.start >= range.end) {
            return;
        }
        let cull_active = !self.uploads.occlusion.is_empty();
        let pipeline = self.draw_pipeline(format, Some(layer_index));
        let mut pipeline_bound = false;
        let mut bound_group: Option<BatchBind> = None;
        let mut vertex_bound = false;
        let first_start = visible_runs[run_start].start.max(range.start);
        let mut batch_idx = self.image_batches.partition_point(|(batch, _)| batch.end <= first_start);
        for raw_run in &visible_runs[run_start..] {
            if raw_run.start >= range.end {
                break;
            }
            let run = raw_run.start.max(range.start)..raw_run.end.min(range.end);
            if self.image_batches.get(batch_idx).is_some_and(|(batch, _)| batch.end <= run.start) {
                batch_idx += self.image_batches[batch_idx..].partition_point(|(batch, _)| batch.end <= run.start);
            }
            while batch_idx < self.image_batches.len() {
                let (batch, bind_kind) = &self.image_batches[batch_idx];
                if batch.start >= run.end {
                    break;
                }
                let span = batch.start.max(run.start)..batch.end.min(run.end);
                let mut draw_vis = |vis: Range<u32>| {
                    if !pipeline_bound {
                        pass.set_pipeline(pipeline);
                        pipeline_bound = true;
                    }
                    if !vertex_bound {
                        pass.set_vertex_buffer(0, self.instances.slice(..));
                        vertex_bound = true;
                    }
                    if bound_group != Some(*bind_kind) {
                        let bind = match *bind_kind {
                            BatchBind::Image(page) => target.images.get(page).and_then(Option::as_ref).unwrap_or(&target.base),
                            BatchBind::Glyph(page) => target.glyphs.get(page).and_then(Option::as_ref).unwrap_or(&target.base),
                        };
                        pass.set_bind_group(0, bind, &[]);
                        bound_group = Some(*bind_kind);
                    }
                    #[cfg(test)]
                    self.layers.tiled.drawn_instances.fetch_add(
                        u64::from(vis.end - vis.start),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    pass.draw(0..4, vis);
                };
                if cull_active {
                    self.uploads.occlusion.for_each_visible(span, cull_end, draw_vis);
                } else {
                    draw_vis(span);
                }
                if batch.end <= run.end {
                    batch_idx += 1;
                } else {
                    break;
                }
            }
        }
    }

    /// Synchronizes per-tile GPU cache residency into `Atlas::resident_cache_tiles`.
    pub(in crate::render) fn sync_resident_cache_tiles(&self, out: &mut HashMap<u64, ResidentTileEntry>) {
        if !out.is_empty() {
            out.clear();
        }
        if !self.layers.tiled.has_targets() {
            return;
        }
        let is_incomplete = |node: u64| self.layers.tiled.active.iter().any(|al| al.node == node && !al.complete);
        for al in &self.layers.tiled.active {
            if !al.complete {
                continue;
            }
            let entry = out
                .entry(al.node)
                .or_insert_with(|| (al.sig, al.tile_size, al.layer_size, Vec::with_capacity(al.tiles.len())));
            for tile in &al.tiles {
                entry.3.push(pack_tile_coord(tile.key.col, tile.key.row));
            }
        }
        for rt in &self.layers.tiled.retained {
            if is_incomplete(rt.key.node) {
                continue;
            }
            let entry = out
                .entry(rt.key.node)
                .or_insert_with(|| (rt.key.sig, rt.tile_size, rt.layer_size, Vec::new()));
            if entry.0 == rt.key.sig && entry.1 == rt.tile_size && entry.2 == rt.layer_size {
                entry.3.push(pack_tile_coord(rt.key.col, rt.key.row));
            }
        }
        for (_, _, _, coords) in out.values_mut() {
            coords.sort_unstable();
            coords.dedup();
        }
    }
}

fn drain_retained_matching(
    retained: &mut Vec<RetainedTile>,
    pred: impl Fn(&RetainedTile) -> bool,
    out: &mut Vec<Target>,
) {
    let mut i = 0;
    while i < retained.len() {
        if pred(&retained[i]) {
            let mut t = retained.swap_remove(i).target;
            t.recycle();
            out.push(t);
        } else {
            i += 1;
        }
    }
}