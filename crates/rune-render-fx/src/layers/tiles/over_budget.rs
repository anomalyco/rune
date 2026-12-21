//! Routes `<= max_dim` `El::cache` layers that overflow the monolithic byte budget (or elided
//! scopes with warm tiles) onto tiled backing.

use std::ops::Range;

use rune_core::FxHashSet;

use super::super::fx_ext::LayersFxExt as _;
use super::super::{LayersFxSlotExt as _, MAX_RETAINED_TARGETS};
use super::super::plan::{Layer, Planned, bucket_of, rect_of};
use super::gpu::has_scroll_fade_blur_ancestor;
use super::resize::{layer_can_inline_on_resize, layer_is_plain_tileable};
use super::{
    ActiveTile, LAYER_TILED_ACCEPTED, MAX_RESIDENT_COORD_POOL, MAX_VISIBLE_RUNS_CAP,
    MAX_VISIBLE_RUNS_POOL, RETAINED_SORT_THRESHOLD, TileAdmission, TileAdmissionQuery, TileGrid,
    TileKey, TiledCandidate, TiledFramePlan, TiledLayers, evaluate_tile_admission_slots,
    retained_has_node, retained_has_node_sig, retained_has_tile, scope_is_tileable,
};

#[inline]
fn shrink_cleared<T>(v: &mut Vec<T>, keep: usize) {
    v.clear();
    if v.capacity() > keep.saturating_mul(2) {
        v.shrink_to(keep);
    }
}

#[inline]
fn shrink_cleared_set<T: Eq + std::hash::Hash>(s: &mut FxHashSet<T>, keep: usize) {
    s.clear();
    if s.capacity() > keep.saturating_mul(2) {
        s.shrink_to(keep);
    }
}

pub(super) fn shrink_tiled_scratch(tiled: &mut TiledLayers, plan_len: usize) {
    let keep = plan_len.max(64);
    if tiled.by_layer.capacity() > 2 * keep {
        tiled.by_layer.shrink_to(keep);
    }
    let active_tiles: usize = tiled.active.iter().map(|al| al.tiles.len()).sum();
    let keep_retained = tiled.retained.len().max(64);
    let keep_nodes = tiled.active.len().max(tiled.retained.len()).max(32);
    let keep_runs = active_tiles.max(tiled.retained.len()).min(MAX_VISIBLE_RUNS_POOL);
    let keep_pool = tiled.active.len().max(tiled.retained.len()).min(MAX_RESIDENT_COORD_POOL);
    shrink_cleared(&mut tiled.layer_flags, keep);
    shrink_cleared(&mut tiled.retained_info, keep_retained);
    shrink_cleared(&mut tiled.retained_taken, keep_retained);
    shrink_cleared(&mut tiled.recycled_scratch, tiled.retained.len().max(16));
    shrink_cleared(&mut tiled.staged_scratch, tiled.active.len().max(16));
    shrink_cleared(&mut tiled.missing_scratch, active_tiles.max(64));
    shrink_cleared_set(&mut tiled.accepted_nodes, tiled.active.len().max(16));
    shrink_cleared_set(&mut tiled.retained_keys, keep_retained);
    shrink_cleared(&mut tiled.sync_incomplete, keep_nodes);
    shrink_cleared(&mut tiled.sync_keep, keep_nodes);
    shrink_vec_pool(&mut tiled.resident_coords_pool, keep_pool, MAX_RESIDENT_COORD_POOL, None);
    let max_runs_cap = keep_runs.saturating_mul(2).min(MAX_VISIBLE_RUNS_POOL);
    shrink_vec_pool(&mut tiled.visible_runs_pool, keep_runs, max_runs_cap, Some(MAX_VISIBLE_RUNS_CAP));
    tiled.resize.shrink();
}

fn shrink_vec_pool<T>(
    pool: &mut Vec<Vec<T>>,
    keep_len: usize,
    max_cap: usize,
    max_inner_cap: Option<usize>,
) {
    if pool.len() > keep_len {
        pool.truncate(keep_len);
    }
    if let Some(inner_cap) = max_inner_cap {
        for buf in pool.iter_mut() {
            buf.clear();
            if buf.capacity() > inner_cap.saturating_mul(2) {
                buf.shrink_to(inner_cap);
            }
        }
    }
    if pool.capacity() > max_cap {
        pool.shrink_to(max_cap);
    }
}

pub(super) fn prepare_dirty_runs(pool: &mut Vec<Vec<Range<u32>>>, dirty_len: usize) -> usize {
    if pool.len() < dirty_len {
        pool.resize_with(dirty_len, Vec::new);
    }
    let base = pool.len() - dirty_len;
    for runs in &mut pool[base..] {
        runs.clear();
    }
    base
}

pub(super) fn finish_dirty_runs(
    pool: &mut Vec<Vec<Range<u32>>>,
    base: usize,
    tiles: &mut [ActiveTile],
    dirty_slots: &[usize],
) {
    let mut write = base;
    for (offset, &slot) in dirty_slots.iter().enumerate() {
        let idx = base + offset;
        if !pool[idx].is_empty() {
            tiles[slot].visible_runs = std::mem::take(&mut pool[idx]);
        } else if pool[idx].capacity() > 0 {
            if write != idx {
                pool.swap(write, idx);
            }
            write += 1;
        }
    }
    pool.truncate(write);
}

#[inline]
pub(super) fn accepted_has_node(
    accepted: &[TiledCandidate],
    set: &mut FxHashSet<u64>,
    node: u64,
) -> bool {
    if accepted.len() <= RETAINED_SORT_THRESHOLD {
        return accepted.iter().any(|c| c.node == node);
    }
    if set.is_empty() {
        set.extend(accepted.iter().map(|c| c.node));
    }
    set.contains(&node)
}

#[inline]
pub(super) fn record_accepted_node(set: &mut FxHashSet<u64>, node: u64) {
    if !set.is_empty() {
        set.insert(node);
    }
}

pub(super) fn has_tiled_ancestor(
    mut parent: Option<usize>,
    plan: &[Layer],
    accepted: &[TiledCandidate],
    layer_flags: &mut Vec<u8>,
) -> bool {
    if accepted.is_empty() || parent.is_none() {
        return false;
    }
    if accepted.len() > RETAINED_SORT_THRESHOLD && layer_flags.is_empty() {
        layer_flags.resize(plan.len(), 0);
        for c in accepted {
            layer_flags[c.layer_index] |= LAYER_TILED_ACCEPTED;
        }
    }
    let use_flags = !layer_flags.is_empty();
    while let Some(p) = parent {
        let hit = if use_flags {
            (layer_flags[p] & LAYER_TILED_ACCEPTED) != 0
        } else {
            accepted.iter().any(|c| c.layer_index == p)
        };
        if hit {
            return true;
        }
        parent = plan[p].parent;
    }
    false
}

fn has_ancestor(mut parent: Option<usize>, plan: &[Layer], pred: impl Fn(usize) -> bool) -> bool {
    while let Some(p) = parent {
        if pred(p) {
            return true;
        }
        parent = plan[p].parent;
    }
    false
}

impl LayersTilesOverBudgetFxExt for crate::Renderer {

    /// Routes `Planned::Inline` `El::cache` layers with `bucket <= max_dim` into `out` when their
    /// monolithic bucket exceeds the remaining monolithic byte budget (excluding already-resident
    /// monolithic hits) or when an elided scope (`begin + 1 == end`) has resident tiles waiting in
    /// `self.layers.tiled.retained`.
    ///
    /// Returns the total retained-target slots reserved across all accepted tiled layers (both
    /// oversized and over-budget). Zero allocations on the common path when cumulative `<= max_dim`
    /// cache demand stays within `cache_budget` and no elided scope has resident tiles.
    fn plan_over_budget_tiled_layers(
        &mut self,
        out: &mut TiledFramePlan,
        isolate: bool,
        max_dim: u32,
        bpp: u64,
    ) -> usize {
        if !isolate || bpp == 0 {
            return 0;
        }
        let Some(tile_size) = TileGrid::effective_tile_size(max_dim) else {
            return 0;
        };
        let budget = self.layers.cache_budget;
        let effects = &self.effects;
        #[cfg(feature = "media")]
        let surfaces = self.surfaces.as_deref();
        #[cfg(not(feature = "media"))]
        let surfaces = None;
        let Some(fx) = self.layers.fx.layers_mut() else {
            return 0;
        };
        let mut retained_info_ready = false;
        let oversized_targets = if out.accepted.is_empty() {
            0
        } else {
            if fx.tiled.retained.len() > RETAINED_SORT_THRESHOLD
                && out.accepted.iter().any(|c| !c.has_contents)
            {
                fx.tiled.fill_retained_info(true);
                retained_info_ready = true;
            }
            count_accepted_tile_targets(&fx.tiled, &out.accepted, retained_info_ready)
        };
        let mut retained_keys_ready = false;
        let reserved_oversized = if oversized_targets == 0 {
            0
        } else {
            let use_retained_set = fx.retained.len() > RETAINED_SORT_THRESHOLD;
            let mut mono_hits = 0usize;
            for l in &fx.plan {
                let r = rect_of(l.edges);
                if !(r[2] > 0.0 && r[3] > 0.0) || l.planned != Planned::Inline {
                    continue;
                }
                let Some(key) = l.cache else { continue };
                let hit = if use_retained_set {
                    if !retained_keys_ready {
                        fx.tiled.retained_keys.clear();
                        fx.tiled.retained_keys.extend(fx.retained.iter().filter_map(|t| t.cache));
                        retained_keys_ready = true;
                    }
                    fx.tiled.retained_keys.contains(&key)
                } else {
                    fx.retained.iter().any(|t| t.cache == Some(key))
                };
                if hit {
                    mono_hits += 1;
                }
            }
            oversized_targets.min(MAX_RETAINED_TARGETS.saturating_sub(mono_hits))
        };
        let has_retained_tiles = !fx.tiled.retained.is_empty();

        // Fast zero-allocation precheck: skip full planning when every `<= max_dim` cached layer
        // fits inside `budget` alongside already-reserved oversized tiles and no elided scope needs
        // warm tiles from `fx.tiled.retained`.
        let mut est_bytes = out.reserved_bytes;
        let mut needs_pass = false;
        for l in &fx.plan {
            if l.planned != Planned::Inline {
                continue;
            }
            let Some((node, sig)) = l.cache else { continue };
            let (bucket, w, h) = bucket_of(rect_of(l.edges));
            if w == 0 || h == 0 || bucket[0] > max_dim || bucket[1] > max_dim {
                continue;
            }
            let hit_bytes = if retained_keys_ready && !fx.tiled.retained_keys.contains(&(node, sig)) {
                0
            } else {
                fx.retained
                    .iter()
                    .find(|t| t.cache == Some((node, sig)))
                    .map_or(0, Self::target_bytes)
            };
            let has_contents = l.begin + 1 < l.end;
            if !has_contents {
                if hit_bytes > 0 {
                    est_bytes = est_bytes.saturating_add(hit_bytes);
                    if est_bytes > budget {
                        needs_pass = true;
                        break;
                    }
                    continue;
                }
                if has_retained_tiles
                    && if retained_info_ready {
                        retained_has_node_sig(&fx.tiled.retained_info, node, sig)
                    } else {
                        fx.tiled
                            .retained
                            .iter()
                            .any(|rt| rt.is_confirmed() && rt.key.node == node && rt.key.sig == sig)
                    }
                {
                    needs_pass = true;
                    break;
                }
                continue;
            }
            let needed = u64::from(bucket[0]) * u64::from(bucket[1]) * bpp;
            est_bytes = est_bytes.saturating_add(if hit_bytes > 0 { hit_bytes } else { needed });
            if est_bytes > budget {
                needs_pass = true;
                break;
            }
        }
        if !needs_pass {
            return reserved_oversized;
        }

        if !retained_info_ready {
            fx.tiled.fill_retained_info(true);
        }
        let retained_info = &fx.tiled.retained_info;
        let layer_flags = &mut fx.tiled.layer_flags;
        layer_flags.clear();
        layer_flags.resize(fx.plan.len(), 0);
        let retained_taken = &mut fx.tiled.retained_taken;
        retained_taken.clear();
        retained_taken.resize(fx.retained.len(), false);
        let accepted_nodes = &mut fx.tiled.accepted_nodes;
        accepted_nodes.clear();
        let resize = &mut fx.tiled.resize;

        // Mirror `Planner::decide_with_target_cap` Pass 1: reserve capacity for resident monolithic
        // hits first so already-resident monolithic caches never thrash or get routed to tiling.
        let mono_budget = budget.saturating_sub(out.reserved_bytes);
        let mono_target_limit = MAX_RETAINED_TARGETS.saturating_sub(reserved_oversized);
        let mut mono_active = 0u64;
        let mut mono_active_caches = 0usize;
        const LAYER_MONO_CLAIMED: u8 = 1 << 0;
        const LAYER_SKIPPED: u8 = 1 << 1;
        for c in &out.accepted {
            if let Some(flag) = layer_flags.get_mut(c.layer_index) {
                *flag |= LAYER_TILED_ACCEPTED;
            }
        }
        for (index, l) in fx.plan.iter().enumerate() {
            let r = rect_of(l.edges);
            if r[2] == 0.0 || r[3] == 0.0 || l.planned != Planned::Inline {
                continue;
            }
            if (layer_flags[index] & LAYER_TILED_ACCEPTED) != 0 {
                continue;
            }
            let Some(key) = l.cache else { continue };
            let Some(at) = fx.retained
                .iter()
                .enumerate()
                .position(|(ri, t)| !retained_taken[ri] && t.cache == Some(key))
            else {
                continue;
            };
            let tb = Self::target_bytes(&fx.retained[at]);
            let over = mono_active.saturating_add(tb) > mono_budget
                || mono_active_caches >= mono_target_limit;
            // Match `Planner::decide_with_target_cap`: a hit with contents yields when over budget;
            // an elided hit (`begin + 1 == end`) borrows its resident monolithic texture to avoid
            // a 1-frame blank flash.
            if over && l.begin + 1 < l.end {
                continue;
            }
            retained_taken[at] = true;
            layer_flags[index] |= LAYER_MONO_CLAIMED;
            if !over {
                mono_active = mono_active.saturating_add(tb);
                mono_active_caches += 1;
            }
        }

        let mut used_bytes = out.reserved_bytes.saturating_add(mono_active);
        let mut used_count = oversized_targets.saturating_add(mono_active_caches);
        let mut reserved_targets = reserved_oversized;

        // Mirror `Planner::decide_with_target_cap` Pass 2: cold monolithic layers that fit keep
        // monolithic backing and reserve their bytes; `<= max_dim` layers that exceed the remaining
        // monolithic byte budget (or elided layers with resident tiles) route to tiling.
        for (index, l) in fx.plan.iter().enumerate() {
            if (layer_flags[index] & (LAYER_MONO_CLAIMED | LAYER_TILED_ACCEPTED)) != 0 {
                continue;
            }
            let r = rect_of(l.edges);
            let parent_blocked = has_ancestor(l.parent, &fx.plan, |p| {
                (layer_flags[p] & (LAYER_SKIPPED | LAYER_MONO_CLAIMED | LAYER_TILED_ACCEPTED)) != 0
            });
            if l.planned == Planned::Hidden || r[2] == 0.0 || r[3] == 0.0 || parent_blocked {
                layer_flags[index] |= LAYER_SKIPPED;
                continue;
            }
            if l.planned != Planned::Inline {
                continue;
            }
            let Some((node, sig)) = l.cache else { continue };
            let (bucket, w, h) = bucket_of(r);
            if w == 0 || h == 0 {
                layer_flags[index] |= LAYER_SKIPPED;
                continue;
            }
            if bucket[0] > max_dim || bucket[1] > max_dim {
                continue;
            }
            let has_contents = l.begin + 1 < l.end;
            let needed = u64::from(bucket[0]) * u64::from(bucket[1]) * bpp;
            let rem_bytes = budget.saturating_sub(used_bytes);
            let rem_targets = MAX_RETAINED_TARGETS.saturating_sub(used_count);

            if has_contents && needed <= rem_bytes && rem_targets > 0 {
                used_bytes = used_bytes.saturating_add(needed);
                used_count = used_count.saturating_add(1);
                continue;
            }

            if !has_contents {
                if !retained_has_node_sig(retained_info, node, sig) {
                    continue;
                }
            } else if needed <= rem_bytes {
                // Only `rem_targets == 0` blocked monolithic admission; cold tiling cannot allocate.
                if retained_has_node(retained_info, node) {
                    out.rejected_nodes.push(node);
                }
                continue;
            }

            if accepted_has_node(&out.accepted, accepted_nodes, node) {
                continue;
            }
            let grid = if layer_is_plain_tileable(l)
                && !has_scroll_fade_blur_ancestor(l.parent, &fx.plan)
                && scope_is_tileable(index, &fx.plan, effects, surfaces) {
                TileGrid::compute(l.edges, l.vis, tile_size)
            } else {
                None
            };
            let Some(grid) = grid else {
                if retained_has_node(retained_info, node) {
                    out.rejected_nodes.push(node);
                }
                continue;
            };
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
                    reserved_targets =
                        reserved_targets.saturating_add(target_count.min(rem_targets));
                    layer_flags[index] |= LAYER_TILED_ACCEPTED;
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
                TileAdmission::Fallback => {
                    if retained_has_node(retained_info, node) {
                        out.rejected_nodes.push(node);
                    }
                }
            }
        }
        reserved_targets
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersTilesOverBudgetFxExt {
    fn plan_over_budget_tiled_layers(&mut self, p0: &mut TiledFramePlan, p1: bool, p2: u32, p3: u64) -> usize;
}

fn count_accepted_tile_targets(
    tiled: &TiledLayers,
    accepted: &[TiledCandidate],
    indexed: bool,
) -> usize {
    let mut total = 0usize;
    for cand in accepted {
        if cand.has_contents {
            total = total.saturating_add(cand.grid.visible_count());
        } else {
            for tp in cand.grid.visible_tiles() {
                let key = TileKey {
                    node: cand.node,
                    sig: cand.sig,
                    col: tp.col,
                    row: tp.row,
                };
                let hit = if indexed {
                    retained_has_tile(
                        &tiled.retained_info,
                        key,
                        &cand.grid,
                        [tp.rect[2] as u32, tp.rect[3] as u32],
                    )
                } else {
                    let want = [tp.rect[2], tp.rect[3]];
                    tiled.retained.iter().any(|rt| {
                        rt.is_confirmed()
                            && rt.key == key
                            && rt.tile_size == cand.grid.tile_size
                            && rt.layer_size == cand.grid.layer_size
                            && rt.target.content_size == want
                    })
                };
                if hit {
                    total = total.saturating_add(1);
                }
            }
        }
    }
    total
}
