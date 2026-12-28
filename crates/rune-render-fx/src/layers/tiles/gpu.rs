//! GPU planning, target materialization, LRU trimming, drawing, and residency sync for tiled
//! `El::cache` layers.

pub(crate) mod draw;
#[cfg(test)]
pub(super) use draw::{saturate_tile_scissor, tile_scissor};

use rune_core::HashMap;
use std::{cmp::Reverse, collections::BinaryHeap, num::NonZeroU32};

use super::super::plan::{Disposition, Layer, Planned, bucket_of, is_scissor_clip, rect_of};
use super::super::{Layers, LayersFxSlotExt as _, MAX_RETAINED_TARGETS, Target, slab};
use super::over_budget::{
    accepted_has_node, finish_dirty_runs, has_tiled_ancestor, prepare_dirty_runs,
    record_accepted_node,
};
use super::resize::{layer_can_inline_on_resize, layer_is_plain_tileable};
use super::{
    ActiveTile, ActiveTiledLayer, LAYER_TILED_ACCEPTED, MAX_VISIBLE_TILES_PER_LAYER,
    RETAINED_SORT_THRESHOLD, ResidentTileEntry, RetainedTile, SYNC_NODE_INDEX_THRESHOLD,
    StagedTiled, TileAdmission, TileAdmissionQuery, TileGrid, TileKey, TiledCandidate,
    TiledFramePlan, evaluate_tile_admission_slots, pack_tile_coord, push_run_index,
    retained_has_node, target_is_reusable, visit_dirty_tile_instances,
};
use crate::layers::LayersPrivFxExt as _;
use crate::layers::fx_ext::LayersFxExt as _;
use crate::layers::fx_ext::LayersBindingsRebindFxExt as _;
use crate::{Blend, Instance, LayerSpec, Renderer};

fn pick_oldest_retained(mono: &[Target], tiled: &[RetainedTile]) -> Option<(bool, usize)> {
    let m = mono.iter().enumerate().map(|(i, t)| (t.last_used, false, i));
    let k = tiled.iter().enumerate().map(|(i, r)| (r.target.last_used, true, i));
    m.chain(k).min().map(|(_, is_tiled, i)| (is_tiled, i))
}

fn evict_retained(
    layers: &mut Layers,
    pick: (bool, usize),
    mono_bytes: &mut u64,
    tiled_bytes: &mut u64,
    recycled: Option<&mut Vec<Target>>,
) {
    let (is_tiled, idx) = pick;
    if is_tiled {
        let mut evicted = layers.tiled.retained.swap_remove(idx).target;
        *tiled_bytes = tiled_bytes.saturating_sub(Renderer::target_bytes(&evicted));
        if let Some(pool) = recycled && target_is_reusable(&evicted) { evicted.recycle(); pool.push(evicted); }
        return;
    }
    let evicted = layers.retained.swap_remove(idx);
    *mono_bytes = mono_bytes.saturating_sub(Renderer::target_bytes(&evicted));
}

#[cfg(feature = "media")]
pub type TileSurfaceRef<'a> = &'a dyn crate::surface_hooks::SurfaceRendererBackend;
#[cfg(not(feature = "media"))]
pub type TileSurfaceRef<'a> = &'a ();

pub fn scope_is_tileable(
    index: usize,
    plan: &[Layer],
    effects: &[(u32, Instance)],
    surfaces: Option<TileSurfaceRef<'_>>,
) -> bool {
    let l = &plan[index];
    let first_eff = effects.partition_point(|&(at, _)| at <= l.begin);
    if effects.get(first_eff).is_some_and(|&(at, _)| at < l.end) {
        return false;
    }
    #[cfg(feature = "media")]
    if let Some(s) = surfaces {
        for k in 0..s.len() {
            let before = s.before_instance(k);
            if before > l.begin && before <= l.end {
                return false;
            }
        }
    }
    #[cfg(not(feature = "media"))]
    let _ = surfaces;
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
            && c.drop_shadow.is_none()
            && c.render_effect.is_none()
            && c.scroll_fade_blur.is_none()
            && c.opacity == 1.0
            && c.blend == Blend::SourceOver
            && c.blend_mode.is_normal()
            && !c.isolated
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
    let pos = pool.iter().position(|t| {
        target_is_reusable(t) && t.texture.width() == bucket[0] && t.texture.height() == bucket[1]
    })?;
    Some(pool.swap_remove(pos))
}

pub(super) fn has_scroll_fade_blur_ancestor(mut parent: Option<usize>, plan: &[Layer]) -> bool {
    while let Some(p) = parent {
        if plan[p].scroll_fade_blur.is_some() {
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
    cache_budget: u64,
    mut recycled: Option<&mut Vec<Target>>,
) {
    let available = cache_budget.saturating_sub(active_bytes);
    let max_kept = MAX_RETAINED_TARGETS.saturating_sub(active_count);
    let mut mono_bytes: u64 = layers.retained.iter().map(Renderer::target_bytes).sum();
    let mut tiled_bytes: u64 = layers.tiled.retained.iter().map(|rt| Renderer::target_bytes(&rt.target)).sum();
    let over = |mb: u64, tb: u64, l: &Layers| {
        mb.saturating_add(tb) > available || l.retained.len() + l.tiled.retained.len() > max_kept
    };
    while over(mono_bytes, tiled_bytes, layers) {
        let Some(pick) = pick_oldest_retained(&layers.retained, &layers.tiled.retained) else { return };
        evict_retained(layers, pick, &mut mono_bytes, &mut tiled_bytes, recycled.as_deref_mut());
        if layers.retained.len() + layers.tiled.retained.len() > RETAINED_SORT_THRESHOLD { break; }
    }
    if !over(mono_bytes, tiled_bytes, layers) { return; }
    // Track live `(last_used, is_tiled, slot)` entries across `swap_remove`s in O(R + K log R),
    // skipping stale indices `>= len` to match repeated linear scans and tie-breaking exactly.
    let mut entries = Vec::with_capacity(layers.retained.len() + layers.tiled.retained.len());
    entries.extend(layers.retained.iter().enumerate().map(|(i, t)| Reverse((t.last_used, false, i))));
    entries.extend(layers.tiled.retained.iter().enumerate().map(|(i, r)| Reverse((r.target.last_used, true, i))));
    let mut heap = BinaryHeap::from(entries);
    while over(mono_bytes, tiled_bytes, layers) {
        let Some(Reverse((_, is_tiled, i))) = heap.pop() else { break };
        let len = if is_tiled { layers.tiled.retained.len() } else { layers.retained.len() };
        if i >= len { continue; }
        evict_retained(layers, (is_tiled, i), &mut mono_bytes, &mut tiled_bytes, recycled.as_deref_mut());
        let moved = if is_tiled { layers.tiled.retained.get(i).map(|r| r.target.last_used) } else { layers.retained.get(i).map(|t| t.last_used) };
        if let Some(used) = moved { heap.push(Reverse((used, is_tiled, i))); }
    }
}

impl Layers {
    /// Drops any retained tiles belonging to a `node` that is now backed monolithically.
    pub fn drop_tiled_for_monolithic(&mut self, spare_cap: u64, max_targets: usize) {
        if self.tiled.retained.is_empty() { return; }
        let use_set =
            self.tiled.retained.len() > 1 && self.targets.len() > SYNC_NODE_INDEX_THRESHOLD;
        if use_set {
            self.tiled.accepted_nodes.clear();
            self.tiled.accepted_nodes.extend(
                self.targets.iter().flatten().filter_map(|t| t.cache.map(|(n, _)| n)),
            );
            if self.tiled.accepted_nodes.is_empty() { return; }
        }
        let mut idx = 0;
        while idx < self.tiled.retained.len() {
            let node = self.tiled.retained[idx].key.node;
            let is_mono = if use_set { self.tiled.accepted_nodes.contains(&node) } else {
                self.targets.iter().flatten().any(|t| t.cache.is_some_and(|(n, _)| n == node))
            };
            if is_mono {
                let evicted = self.tiled.retained.swap_remove(idx).target;
                if target_is_reusable(&evicted) { self.park(evicted, spare_cap, max_targets); }
            } else {
                idx += 1;
            }
        }
    }

    /// Trims both monolithic and tiled retained caches jointly by LRU `last_used` after active
    /// targets for the current frame are settled.
    pub fn trim_combined_retained(&mut self, cache_budget: u64) {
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
        self.trim_retained_with_count(active_bytes.saturating_add(tb), active_count + tc, cache_budget);
    }

    /// Drops the oldest entries across `self.retained` and `self.tiled.retained` until both the
    /// remaining byte budget and `MAX_RETAINED_TARGETS` hold them.
    pub fn trim_retained_with_count(&mut self, active_bytes: u64, active_count: usize, cache_budget: u64) {
        trim_retained_inner(self, active_bytes, active_count, cache_budget, None);
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "windows",
        any(test, feature = "test-hooks")
    ))]
    pub fn clear_tiled_cache_tags(&mut self, spare_cap: u64, max_targets: usize) {
        self.tiled.by_layer.clear();
        self.tiled.clear_resize_flight();
        for layer in std::mem::take(&mut self.tiled.active) {
            for tile in layer.tiles {
                if target_is_reusable(&tile.target) {
                    self.park(tile.target, spare_cap, max_targets);
                }
            }
        }
        for rt in std::mem::take(&mut self.tiled.retained) {
            if target_is_reusable(&rt.target) {
                self.park(rt.target, spare_cap, max_targets);
            }
        }
    }
}

impl LayersTilesGpuFxExt for crate::Renderer {
    /// Selects oversized `El::cache` layers eligible for tiled backing this frame.
    /// Zero allocations on the common path when no layer exceeds `max_dim`.
    fn plan_tiled_layers(&mut self, isolate: bool, max_dim: u32, bpp: u64) -> TiledFramePlan {
        let mut out = TiledFramePlan::default();
        if !isolate {
            return out;
        }
        let Some(tile_size) = TileGrid::effective_tile_size(max_dim) else {
            return out;
        };
        let budget = self.layers.cache_budget;
        let effects = &self.effects;
        #[cfg(feature = "media")]
        let surfaces = self.surfaces.as_deref();
        #[cfg(not(feature = "media"))]
        let surfaces = None;
        let Some(fx) = self.layers.fx.layers_mut() else {
            return out;
        };
        let has_oversized = fx.plan.iter().any(|l| {
            if l.planned != Planned::Inline || l.cache.is_none() {
                return false;
            }
            let (bucket, w, h) = bucket_of(rect_of(l.edges));
            w > 0 && h > 0 && (bucket[0] > max_dim || bucket[1] > max_dim)
        });
        if !has_oversized {
            return out;
        }
        // Reserve capacity for resident monolithic hits first so existing onscreen caches never thrash.
        let (mut used_bytes, mut used_count) = (0u64, 0usize);
        let use_map = fx.retained.len() > SYNC_NODE_INDEX_THRESHOLD && fx.plan.len() > 1;
        let mut retained_bytes: HashMap<(u64, u64), u64> = HashMap::default();
        if use_map {
            retained_bytes.reserve(fx.retained.len());
            for t in &fx.retained {
                if let Some(key) = t.cache { retained_bytes.entry(key).or_insert_with(|| Self::target_bytes(t)); }
            }
        }
        if !fx.retained.is_empty() && (!use_map || !retained_bytes.is_empty()) {
            for l in &fx.plan {
                let r = rect_of(l.edges);
                if r[2] == 0.0 || r[3] == 0.0 || l.planned != Planned::Inline { continue; }
                let Some(key) = l.cache else { continue };
                let tb = if use_map { retained_bytes.get(&key).copied() } else {
                    fx.retained.iter().find(|t| t.cache == Some(key)).map(Self::target_bytes)
                };
                if let Some(tb) = tb && used_bytes.saturating_add(tb) <= budget && used_count < MAX_RETAINED_TARGETS {
                    used_bytes += tb;
                    used_count += 1;
                }
            }
        }
        fx.tiled.fill_retained_info(true);
        let retained_info = &fx.tiled.retained_info;
        let layer_flags = &mut fx.tiled.layer_flags;
        layer_flags.clear();
        let accepted_nodes = &mut fx.tiled.accepted_nodes;
        accepted_nodes.clear();
        let resize = &mut fx.tiled.resize;
        for (index, l) in fx.plan.iter().enumerate() {
            if l.planned != Planned::Inline {
                continue;
            }
            let Some((node, sig)) = l.cache else { continue };
            let (bucket, w, h) = bucket_of(rect_of(l.edges));
            if w == 0 || h == 0 || (bucket[0] <= max_dim && bucket[1] <= max_dim) {
                continue;
            }
            if accepted_has_node(&out.accepted, accepted_nodes, node) {
                continue;
            }
            let grid = if layer_is_plain_tileable(l)
                && !has_tiled_ancestor(l.parent, &fx.plan, &out.accepted, layer_flags)
                && !has_scroll_fade_blur_ancestor(l.parent, &fx.plan)
                && scope_is_tileable(index, &fx.plan, effects, surfaces) {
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
            let allow_inline = has_contents && layer_can_inline_on_resize(l, &fx.plan);
            let query = TileAdmissionQuery {
                node, sig, grid: &grid, has_contents, bpp, remaining_bytes: rem_bytes, remaining_targets: rem_targets,
            };
            match evaluate_tile_admission_slots(&query, retained_info) {
                TileAdmission::Admit { .. }
                    if resize.should_inline(node, grid.layer_size, allow_inline) =>
                {
                    if retained_has_node(retained_info, node) {
                        out.rejected_nodes.push(node);
                    }
                }
                TileAdmission::Admit {
                    bytes,
                    target_count,
                    complete,
                    ..
                } => {
                    used_bytes = used_bytes.saturating_add(bytes);
                    used_count = used_count.saturating_add(target_count);
                    out.reserved_bytes = out.reserved_bytes.saturating_add(bytes.min(rem_bytes));
                    if let Some(flag) = layer_flags.get_mut(index) {
                        *flag |= LAYER_TILED_ACCEPTED;
                    }
                    record_accepted_node(accepted_nodes, node);
                    out.accepted.push(TiledCandidate {
                        layer_index: index,
                        node,
                        sig,
                        grid,
                        has_contents,
                        complete,
                    });
                }
                TileAdmission::Fallback => out.rejected_nodes.push(node),
            }
        }
        out
    }

    /// Materializes accepted tiled layers in two passes (claim all hits first, then evict LRU once
    /// and recycle/allocate exact-bucket targets) so one layer can never evict another's warm hit.
    fn commit_tiled_layers(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        instances: &[Instance],
        tiled_plan: TiledFramePlan,
        spare_cap: u64,
    ) {
        if tiled_plan.accepted.is_empty() && tiled_plan.rejected_nodes.is_empty() {
            return;
        }
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        let mut recycled = std::mem::take(&mut fx.tiled.recycled_scratch);
        recycled.clear();
        if !fx.tiled.retained.is_empty() {
            let (rejected, accepted) = (&tiled_plan.rejected_nodes, &tiled_plan.accepted);
            let use_lookup = rejected.len() + accepted.len() > RETAINED_SORT_THRESHOLD;
            let mut specs: HashMap<u64, (u64, u32, [u32; 2])> = HashMap::default();
            if use_lookup {
                fx.tiled.accepted_nodes.clear();
                fx.tiled.accepted_nodes.extend(rejected.iter().copied());
                specs.reserve(accepted.len());
                for c in accepted {
                    let spec = (c.sig, c.grid.tile_size, c.grid.layer_size);
                    if specs.insert(c.node, spec).is_some_and(|prev| prev != spec) { fx.tiled.accepted_nodes.insert(c.node); }
                }
            }
            let rej_set = &fx.tiled.accepted_nodes;
            drain_retained_matching(&mut fx.tiled.retained, |rt| {
                !rt.is_confirmed() || if use_lookup {
                    rej_set.contains(&rt.key.node) || specs.get(&rt.key.node).is_some_and(|&s| (rt.key.sig, rt.tile_size, rt.layer_size) != s)
                } else {
                    rejected.contains(&rt.key.node) || accepted.iter().any(|c| {
                        c.node == rt.key.node && (rt.key.sig, rt.tile_size, rt.layer_size) != (c.sig, c.grid.tile_size, c.grid.layer_size)
                    })
                }
            }, &mut recycled);
        }
        if !tiled_plan.accepted.is_empty() {
            fx.tiled.by_layer.clear();
            fx.tiled
                .by_layer
                .resize(fx.plan.len(), None);
        }
        let stamp = fx.frame_stamp;
        let ctx = self.descriptor_ctx(staging);
        let bpp = u64::from(self.layer_format().block_copy_size(None).unwrap());
        let cache_budget = self.layers.cache_budget;
        let max_targets = self.layers.spare_policy.max_targets;
        let fx = self.layers.fx.layers_mut().unwrap();
        let mut mono_active_bytes = 0u64;
        let mut mono_active_count = 0usize;
        for t in fx.targets.iter().flatten() {
            if t.cache.is_some() {
                mono_active_bytes = mono_active_bytes.saturating_add(Self::target_bytes(t));
                mono_active_count += 1;
            }
        }
        let retained_indexed = !tiled_plan.accepted.is_empty() && fx.tiled.prepare_retained_lookup();
        let mut staged = std::mem::take(&mut fx.tiled.staged_scratch);
        staged.clear();
        staged.reserve(tiled_plan.accepted.len());
        let mut missing = std::mem::take(&mut fx.tiled.missing_scratch);
        missing.clear();
        let mut total_hit_bytes = 0u64;
        let mut total_hit_count = 0usize;
        let mut total_missing_bytes = 0u64;
        let mut total_missing_count = 0usize;
        for cand in tiled_plan.accepted {
            let idx = cand.layer_index;
            {
                let fx = self.layers.fx.layers_mut().unwrap();
                fx.plan[idx].planned = Planned::Inline;
                let vis = fx.plan[idx].vis;
                fx.planner.dispositions[idx] = Disposition::Tiled { rect: rect_of(vis) };
            }
            let mut tiles: Vec<ActiveTile> = Vec::with_capacity(cand.grid.visible_count());
            let missing_start = missing.len();
            let mut woke_stale = false;
            for tp in cand.grid.visible_tiles() {
                let key = TileKey {
                    node: cand.node,
                    sig: cand.sig,
                    col: tp.col,
                    row: tp.row,
                };
                let want = [tp.rect[2], tp.rect[3]];
                if let Some(mut t) = self.layers.fx.layers_mut().unwrap().tiled.take_retained_tile(
                    retained_indexed, key, cand.grid.tile_size, cand.grid.layer_size, want,
                ) {
                    self.rebind_if_stale(device, &mut t);
                    let borrowed_stale = t.image_invalidated;
                    t.cache = (!borrowed_stale).then_some((cand.node, cand.sig));
                    if !borrowed_stale { t.last_used = stamp; }
                    if borrowed_stale && !woke_stale && let Some(wake) = &self.frame_wake {
                        wake.notify();
                        woke_stale = true;
                    }
                    total_hit_bytes = total_hit_bytes.saturating_add(Self::target_bytes(&t));
                    total_hit_count += 1;
                    tiles.push(ActiveTile {
                        key,
                        rect: tp.rect,
                        needs_render: false,
                        visible_runs: Vec::new(),
                        target: t,
                    });
                } else if cand.has_contents {
                    total_missing_bytes = total_missing_bytes
                        .saturating_add(u64::from(tp.bucket[0]) * u64::from(tp.bucket[1]) * bpp);
                    total_missing_count += 1;
                    missing.push(tp);
                }
            }
            staged.push(StagedTiled {
                cand,
                tiles,
                missing: missing_start..missing.len(),
            });
        }
        if total_missing_count > 0 {
            let need_bytes = mono_active_bytes
                .saturating_add(total_hit_bytes)
                .saturating_add(total_missing_bytes);
            let need_count = mono_active_count + total_hit_count + total_missing_count;
            trim_retained_inner(
                self.layers.fx.layers_mut().unwrap(),
                need_bytes,
                need_count,
                cache_budget,
                Some(&mut recycled),
            );
        }
        for mut cur in staged.drain(..) {
            let TiledCandidate {
                layer_index: idx,
                node,
                sig,
                grid,
                complete,
                ..
            } = cur.cand;
            let missing_range = cur.missing;
            for mi in missing_range.clone() {
                let tp = missing[mi];
                let key = TileKey {
                    node,
                    sig,
                    col: tp.col,
                    row: tp.row,
                };
                let mut t = if let Some(mut r) = take_exact_bucket(&mut recycled, tp.bucket) {
                    self.layers.fx.layers_mut().unwrap().slabs.reset_slot(r.slab_slot.index());
                    self.rebind_if_stale(device, &mut r);
                    crate::build_obs::emit_layer_target_allocated(tp.bucket, r.texture.format(), true);
                    r
                } else if let Some(mut s) = take_exact_bucket(&mut self.layers.fx.layers_mut().unwrap().spare, tp.bucket) {
                    self.layers.fx.layers_mut().unwrap().slabs.reset_slot(s.slab_slot.index());
                    self.rebind_if_stale(device, &mut s);
                    crate::build_obs::emit_layer_target_allocated(tp.bucket, s.texture.format(), true);
                    s
                } else {
                    let rest = &missing[mi + 1..];
                    recycled.retain(|r| {
                        let sz = [r.texture.width(), r.texture.height()];
                        rest.iter().any(|m| m.bucket == sz)
                    });
                    self.make_target(device, tp.bucket)
                };
                t.invalidate_render_reuse();
                t.blur = None;
                t.shader = None;
                t.image_invalidated = false;
                t.cache = Some((node, sig));
                t.last_used = stamp;
                t.content_size = [tp.rect[2], tp.rect[3]];
                self.layers.fx.layers_mut().unwrap().slabs.write_projection_cached(
                    t.slab_slot.index(),
                    tp.rect,
                    ctx,
                    &mut self.layers.descriptor_commit,
                );
                cur.tiles.push(ActiveTile {
                    key,
                    rect: tp.rect,
                    needs_render: true,
                    visible_runs: Vec::new(),
                    target: t,
                });
            }
            rune_core::sort::small_sort_unstable_by(&mut cur.tiles, |a, b| {
                pack_tile_coord(a.key.col, a.key.row) < pack_tile_coord(b.key.col, b.key.row)
            });
            let fx = self.layers.fx.layers_mut().unwrap();
            if !missing_range.is_empty() {
                #[cfg(any(test, feature = "test-hooks"))]
                let skip_cull = fx.tiled.disable_spatial_cull;
                #[cfg(not(any(test, feature = "test-hooks")))]
                let skip_cull = false;
                if skip_cull {
                    let l = fx.plan[idx];
                    let full = l.begin.saturating_add(1)..l.end.min(instances.len() as u32);
                    if !full.is_empty() {
                        for tile in &mut cur.tiles {
                            if tile.needs_render {
                                let mut runs = fx.tiled.visible_runs_pool.pop().unwrap_or_default();
                                runs.clear();
                                runs.push(full.clone());
                                tile.visible_runs = runs;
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
                        let pool = &mut fx.tiled.visible_runs_pool;
                        let base = prepare_dirty_runs(pool, dirty_len);
                        let dirty_runs = &mut pool[base..];
                        visit_dirty_tile_instances(
                            instances,
                            &fx.plan,
                            idx,
                            &grid,
                            &dirty_coords[..dirty_len],
                            |dirty_idx, inst_idx| {
                                push_run_index(&mut dirty_runs[dirty_idx], inst_idx);
                            },
                        );
                        finish_dirty_runs(pool, base, &mut cur.tiles, &dirty_slots[..dirty_len]);
                    }
                }
            }
            let l = fx.plan[idx];
            for tile in &cur.tiles {
                let mut quad = Instance::begin_layer(
                    tile.rect,
                    l.clip,
                    LayerSpec {
                        opacity: l.opacity,
                        blend: l.blend,
                        ..Default::default()
                    },
                );
                quad.fade = l.fade;
                if !crate::layers_core::policy::is_sdr_8bit(tile.target.texture.format()) {
                    quad = quad.with_layer_dither(l.dither);
                }
                fx.slabs.write_quad_cached(
                    tile.target.slab_slot.index(),
                    &quad,
                    ctx,
                    &mut self.layers.descriptor_commit,
                );
            }
            let active_slot = fx.tiled.active.len();
            fx.tiled.by_layer[idx] = NonZeroU32::new(
                u32::try_from(active_slot + 1).expect("tiled layer slot fits in u32"),
            );
            fx.tiled.active.push(ActiveTiledLayer {
                layer_index: idx,
                node,
                sig,
                tile_size: grid.tile_size,
                layer_size: grid.layer_size,
                complete,
                tiles: cur.tiles,
            });
            #[cfg(any(test, feature = "test-hooks"))]
            fx.watch_peak();
        }
        let fx = self.layers.fx.layers_mut().unwrap();
        for t in recycled.drain(..) {
            fx.park(t, spare_cap, max_targets);
        }
        missing.clear();
        fx.tiled.recycled_scratch = recycled;
        fx.tiled.staged_scratch = staged;
        fx.tiled.missing_scratch = missing;
    }

    /// Rebinds each active tile's composite bind group to its nearest materialized parent target.
    fn rebind_tiled_composites(&mut self, device: &rune_gpu::Device) {
        let Some((slab_gen, active_len)) = self
            .layers
            .fx
            .layers_ref()
            .map(|fx| (fx.slabs.generation(), fx.tiled.active.len()))
        else {
            return;
        };
        for active_idx in 0..active_len {
            let layer_parent = {
                let fx = self.layers.fx.layers_ref().unwrap();
                let layer_index = fx.tiled.active[active_idx].layer_index;
                fx.plan[layer_index].parent
            };
            let parent = self.layer_target(layer_parent);
            let fx = self.layers.fx.layers_mut().unwrap();
            let parent_key = parent.map(|p| {
                let pt = fx.targets[p].as_ref().unwrap();
                (pt.identity, pt.slab_slot.index())
            });
            let tile_count = fx.tiled.active[active_idx].tiles.len();
            for tile_idx in 0..tile_count {
                let target = &fx.tiled.active[active_idx].tiles[tile_idx].target;
                if target.composite_parent == parent_key
                    && (parent_key.is_none() || target.composite_slab_gen == slab_gen)
                {
                    continue;
                }
                let composite = {
                    let parent_proj = parent_key.and_then(|(_, slot)| {
                        fx.slabs.projection_binding(slot)
                    });
                    let tex = &target.texture;
                    slab::bind_group(
                        device,
                        &self.bind_layout,
                        &self.globals,
                        &self.spatial_buf,
                        self.uber.outlines(),
                        &self.atlas,
                        tex,
                        &self.image_sampler,
                        parent_proj,
                    )
                };
                let t = &mut fx.tiled.active[active_idx].tiles[tile_idx].target;
                t.composite = composite;
                t.composite_parent = parent_key;
                t.composite_slab_gen = slab_gen;
            }
        }
    }

    /// Registers read dependencies on every active tiled cache target with a bound composite quad
    /// so later frames allocate a fresh target instead of recycling it while `encoder` remains
    /// unsubmitted.
    fn record_tiled_layer_reads(&self, encoder: &mut rune_gpu::CommandEncoder) {
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let count: usize = fx.tiled.active.iter().map(|al| al.tiles.len()).sum();
        if count == 0 {
            return;
        }
        let mut first = None;
        let mut readers = Vec::new();
        for al in &fx.tiled.active {
            for tile in &al.tiles {
                if fx.slabs.quad_slice(tile.target.slab_slot.index()).is_some() {
                    let sync = std::sync::Arc::clone(&tile.target.encode_sync);
                    if readers.is_empty() && first.is_none() {
                        first = Some(sync);
                    } else {
                        if let Some(prev) = first.take() {
                            readers.reserve(count);
                            readers.push(prev);
                        }
                        readers.push(sync);
                    }
                }
            }
        }
        if !readers.is_empty() {
            self.layers.encode_tracker.record_readers(encoder, readers);
        } else if let Some(only) = first {
            self.layers.encode_tracker.record_reader(encoder, only);
        }
    }

    /// Returns whether any active tiled `El::cache` target was scheduled for rendering this frame.
    #[inline]
    fn has_pending_tile_renders(&self) -> bool {
        self.layers.fx.layers_ref().is_some_and(|fx| fx.tiled.has_pending_renders())
    }

    /// Synchronizes per-tile GPU cache residency into `Atlas::resident_cache_tiles`, reusing
    /// existing and pooled `Vec<u64>` coordinate buffers across frames.
    fn sync_resident_cache_tiles(&mut self, out: &mut HashMap<u64, ResidentTileEntry>) {
        if let Some(fx) = self.layers.fx.layers_mut() {
            fx.tiled.sync_resident_tiles(out);
        } else if !out.is_empty() {
            out.clear();
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersTilesGpuFxExt {
    fn plan_tiled_layers(&mut self, p0: bool, p1: u32, p2: u64) -> TiledFramePlan;
    fn commit_tiled_layers(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: &[Instance], p3: TiledFramePlan, p4: u64);
    fn rebind_tiled_composites(&mut self, p0: &rune_gpu::Device);
    fn record_tiled_layer_reads(&self, p0: &mut rune_gpu::CommandEncoder);
    fn has_pending_tile_renders(&self) -> bool;
    fn sync_resident_cache_tiles(&mut self, p0: &mut HashMap<u64, ResidentTileEntry>);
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
            let reusable = target_is_reusable(&t);
            t.recycle();
            if reusable {
                out.push(t);
            }
        } else {
            i += 1;
        }
    }
}
