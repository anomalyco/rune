//! Routes `<= max_dim` `El::cache` layers that overflow the monolithic byte budget (or elided
//! scopes with warm tiles) onto tiled backing.

use super::super::MAX_RETAINED_TARGETS;
use super::super::plan::{Layer, Planned, bucket_of, rect_of};
use super::{
    RetainedTileInfo, TileAdmission, TileGrid, TileKey, TiledCandidate, TiledFramePlan,
    evaluate_tile_admission, scope_is_tileable,
};
use crate::{Blend, Renderer};

fn has_ancestor(mut parent: Option<usize>, plan: &[Layer], pred: impl Fn(usize) -> bool) -> bool {
    while let Some(p) = parent {
        if pred(p) {
            return true;
        }
        parent = plan[p].parent;
    }
    false
}

impl Renderer {
    fn count_accepted_tile_targets(&self, accepted: &[TiledCandidate]) -> usize {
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
                    let want = [tp.rect[2], tp.rect[3]];
                    if self.layers.tiled.retained.iter().any(|rt| {
                        rt.key == key
                            && rt.tile_size == cand.grid.tile_size
                            && rt.layer_size == cand.grid.layer_size
                            && rt.target.content_size == want
                    }) {
                        total = total.saturating_add(1);
                    }
                }
            }
        }
        total
    }

    /// Routes `Planned::Inline` `El::cache` layers with `bucket <= max_dim` into `out` when their
    /// monolithic bucket exceeds the remaining monolithic byte budget (excluding already-resident
    /// monolithic hits) or when an elided scope (`begin + 1 == end`) has resident tiles waiting in
    /// `self.layers.tiled.retained`.
    ///
    /// Returns the total retained-target slots reserved across all accepted tiled layers (both
    /// oversized and over-budget). Zero allocations on the common path when cumulative `<= max_dim`
    /// cache demand stays within `cache_budget` and no elided scope has resident tiles.
    pub fn plan_over_budget_tiled_layers(
        &self,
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
        let oversized_targets = if out.accepted.is_empty() {
            0
        } else {
            self.count_accepted_tile_targets(&out.accepted)
        };
        let reserved_oversized = if oversized_targets == 0 {
            0
        } else {
            let mono_hits = self
                .layers
                .plan
                .iter()
                .filter(|l| {
                    let r = rect_of(l.edges);
                    r[2] > 0.0
                        && r[3] > 0.0
                        && l.planned == Planned::Inline
                        && l.cache.is_some_and(|key| {
                            self.layers.retained.iter().any(|t| t.cache == Some(key))
                        })
                })
                .count();
            oversized_targets.min(MAX_RETAINED_TARGETS.saturating_sub(mono_hits))
        };
        let budget = self.layers.cache_budget;
        let has_retained_tiles = !self.layers.tiled.retained.is_empty();

        // Fast zero-allocation precheck: skip full planning when every `<= max_dim` cached layer
        // fits inside `budget` alongside already-reserved oversized tiles and no elided scope needs
        // warm tiles from `self.layers.tiled.retained`.
        let mut est_bytes = out.reserved_bytes;
        let mut needs_pass = false;
        for l in &self.layers.plan {
            if l.planned != Planned::Inline {
                continue;
            }
            let Some((node, sig)) = l.cache else { continue };
            let (bucket, w, h) = bucket_of(rect_of(l.edges));
            if w == 0 || h == 0 || bucket[0] > max_dim || bucket[1] > max_dim {
                continue;
            }
            let hit_bytes = self
                .layers
                .retained
                .iter()
                .find(|t| t.cache == Some((node, sig)))
                .map_or(0, Self::target_bytes);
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
                    && self
                        .layers
                        .tiled
                        .retained
                        .iter()
                        .any(|rt| rt.key.node == node && rt.key.sig == sig)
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

        let retained_info: Vec<RetainedTileInfo> = self
            .layers
            .tiled
            .retained
            .iter()
            .map(|rt| RetainedTileInfo {
                key: rt.key,
                tile_size: rt.tile_size,
                layer_size: rt.layer_size,
                content_size: [
                    rt.target.content_size[0] as u32,
                    rt.target.content_size[1] as u32,
                ],
                bytes: Self::target_bytes(&rt.target),
            })
            .collect();

        // Mirror `Planner::decide_with_target_cap` Pass 1: reserve capacity for resident monolithic
        // hits first so already-resident monolithic caches never thrash or get routed to tiling.
        let mono_budget = budget.saturating_sub(out.reserved_bytes);
        let mono_target_limit = MAX_RETAINED_TARGETS.saturating_sub(reserved_oversized);
        let mut mono_active = 0u64;
        let mut mono_active_caches = 0usize;
        const LAYER_MONO_CLAIMED: u8 = 1 << 0;
        const LAYER_SKIPPED: u8 = 1 << 1;
        let mut layer_flags = vec![0u8; self.layers.plan.len()];
        let mut retained_taken = vec![false; self.layers.retained.len()];
        for (index, l) in self.layers.plan.iter().enumerate() {
            let r = rect_of(l.edges);
            if r[2] == 0.0 || r[3] == 0.0 || l.planned != Planned::Inline {
                continue;
            }
            if out.accepted.iter().any(|c| c.layer_index == index) {
                continue;
            }
            let Some(key) = l.cache else { continue };
            let Some(at) = self
                .layers
                .retained
                .iter()
                .enumerate()
                .position(|(ri, t)| !retained_taken[ri] && t.cache == Some(key))
            else {
                continue;
            };
            let tb = Self::target_bytes(&self.layers.retained[at]);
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
        for (index, l) in self.layers.plan.iter().enumerate() {
            if (layer_flags[index] & LAYER_MONO_CLAIMED) != 0
                || out.accepted.iter().any(|c| c.layer_index == index)
            {
                continue;
            }
            let r = rect_of(l.edges);
            let parent_blocked = has_ancestor(l.parent, &self.layers.plan, |p| {
                (layer_flags[p] & (LAYER_SKIPPED | LAYER_MONO_CLAIMED)) != 0
                    || out.accepted.iter().any(|c| c.layer_index == p)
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
                let has_warm_tiles = retained_info
                    .iter()
                    .any(|r| r.key.node == node && r.key.sig == sig);
                if !has_warm_tiles {
                    continue;
                }
            } else if needed <= rem_bytes {
                // Only `rem_targets == 0` blocked monolithic admission; cold tiling cannot allocate.
                if retained_info.iter().any(|r| r.key.node == node) {
                    out.rejected_nodes.push(node);
                }
                continue;
            }

            if out.accepted.iter().any(|c| c.node == node) {
                continue;
            }
            let plain = l.blur == 0.0
                && l.shader.is_none()
                && l.mask.is_none()
                && l.motion_blur.is_none()
                && l.turn.is_none()
                && !l.free
                && l.blend == Blend::SourceOver
                && l.blend_mode.is_normal();
            let grid = if plain
                && scope_is_tileable(
                    index,
                    &self.layers.plan,
                    &self.effects,
                    {
                        #[cfg(feature = "media")]
                        { self.surfaces.as_ref() }
                        #[cfg(not(feature = "media"))]
                        { None }
                    },
                ) {
                TileGrid::compute(l.edges, l.vis, tile_size)
            } else {
                None
            };
            let Some(grid) = grid else {
                if retained_info.iter().any(|r| r.key.node == node) {
                    out.rejected_nodes.push(node);
                }
                continue;
            };
            match evaluate_tile_admission(
                node,
                sig,
                &grid,
                has_contents,
                bpp,
                &retained_info,
                rem_bytes,
                rem_targets,
            ) {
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
                    if retained_info.iter().any(|r| r.key.node == node) {
                        out.rejected_nodes.push(node);
                    }
                }
            }
        }
        reserved_targets
    }
}
