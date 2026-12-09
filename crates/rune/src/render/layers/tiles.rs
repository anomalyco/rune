//! Viewport-culled tiled backing for oversized or over-budget [`El::cache`](crate::El::cache) layers.
//!
//! When an eligible cached layer exceeds `MAX_CACHE_DIM` (or the device's `max_texture_dimension_2d`)
//! on either axis, or its monolithic bucket exceeds the remaining monolithic byte budget, it is
//! partitioned in layer-local device pixels into disjoint `512×512` tiles
//! (with edge tiles rounded up to 64-pixel buckets). Only tiles intersecting the visible clip and
//! viewport are allocated and rasterized; scrolled-away tiles stay in a shared LRU retained pool
//! bounded strictly by `Layers::cache_budget` and `MAX_RETAINED_TARGETS`.
//!
//! Each tile composites via the existing `KIND_LAYER` path with zero `.wgsl` edits: tiles are
//! strictly disjoint integer rectangles (`any(p < 0.0) || any(p >= rect.zw)` discards outside each
//! tile), so group opacity, rounded clips, and soft fades match a monolithic target bit-for-bit.

use std::collections::HashMap;
use std::ops::Range;

use super::plan::{Layer, Planned, bucket_of, rect_of};
use super::{Layers, MAX_RETAINED_TARGETS, Renderer, Target};
use crate::render::{Blend, Instance, Kind};

mod gpu;
use gpu::scope_is_tileable;

#[cfg(test)]
#[path = "tiles_tests.rs"]
mod tests;

/// Edge length of one square `El::cache` tile in device pixels (multiple of 64 px bucket).
pub(crate) const CACHE_TILE_SIZE: u32 = 512;
/// Maximum width or height (device pixels) eligible for tiled `El::cache` backing.
/// Safely inside `NO_CLIP` (`±1e6`) and IEEE 754 `f32` exact integer range (`2^24`).
pub(crate) const MAX_TILED_CACHE_DIM: u32 = 1 << 18;
/// Maximum absolute coordinate (device pixels) eligible for tiled `El::cache` backing so every
/// tile edge `origin + col * tile_size` is bit-exact in `f32` and unclipped by `NO_CLIP`.
pub(crate) const MAX_TILED_COORD: f32 = (1u32 << 19) as f32;
/// Hard cap on visible tiles for a single layer in one frame.
pub(crate) const MAX_VISIBLE_TILES_PER_LAYER: usize = 256;
/// Allocation bucket quantum matching `plan::BUCKET`.
const TILE_BUCKET: u32 = 64;

/// Per-node tile residency record stored on `Atlas::resident_cache_tiles`:
/// `(signature, tile_size, [layer_w, layer_h], sorted_row_major_packed_coords)`.
pub(crate) type ResidentTileEntry = (u64, u32, [u32; 2], Vec<u64>);

/// Returns `true` when `edges` (`[x0, y0, x1, y1]`, device px) are finite, non-empty, within
/// [`MAX_TILED_COORD`], and within [`MAX_TILED_CACHE_DIM`] per axis.
#[inline]
pub(crate) fn can_tile_cache_bounds(edges: [f32; 4]) -> bool {
    if !edges.iter().all(|v| v.is_finite() && v.abs() <= MAX_TILED_COORD) {
        return false;
    }
    let w = edges[2] - edges[0];
    let h = edges[3] - edges[1];
    w > 0.0 && h > 0.0 && w <= MAX_TILED_CACHE_DIM as f32 && h <= MAX_TILED_CACHE_DIM as f32
}

/// Packs `(col, row)` into a sortable `u64` in row-major order (`row` in high 32 bits).
#[inline]
pub(crate) const fn pack_tile_coord(col: u32, row: u32) -> u64 {
    ((row as u64) << 32) | (col as u64)
}

/// Unique cache identity for one tile of a cached subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TileKey {
    pub(crate) node: u64,
    pub(crate) sig: u64,
    pub(crate) col: u32,
    pub(crate) row: u32,
}

/// Placement of one visible tile in window device pixels alongside its 64-px bucket size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TilePlacement {
    pub(crate) col: u32,
    pub(crate) row: u32,
    pub(crate) rect: [f32; 4],
    pub(crate) bucket: [u32; 2],
}

/// Pure geometric layout of a tiled layer's grid and visible tile window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TileGrid {
    pub(crate) origin: [f32; 2],
    pub(crate) layer_size: [u32; 2],
    pub(crate) tile_size: u32,
    #[cfg(test)]
    pub(crate) cols: u32,
    #[cfg(test)]
    pub(crate) rows: u32,
    pub(crate) col_start: u32,
    pub(crate) col_end: u32,
    pub(crate) row_start: u32,
    pub(crate) row_end: u32,
}

impl TileGrid {
    /// Returns the tile edge length usable under `max_dim` (64-px aligned, up to [`CACHE_TILE_SIZE`]).
    #[inline]
    pub(crate) const fn effective_tile_size(max_dim: u32) -> Option<u32> {
        if max_dim < TILE_BUCKET {
            return None;
        }
        let aligned = (max_dim / TILE_BUCKET) * TILE_BUCKET;
        Some(if aligned < CACHE_TILE_SIZE { aligned } else { CACHE_TILE_SIZE })
    }

    /// Computes a layer's tile grid and the subset of tiles intersecting `vis`.
    /// Returns `None` if `tile_size` is invalid or `edges`/`vis` are non-finite or out of bounds.
    pub(crate) fn compute(edges: [f32; 4], vis: [f32; 4], tile_size: u32) -> Option<Self> {
        if tile_size < TILE_BUCKET || !tile_size.is_multiple_of(TILE_BUCKET) {
            return None;
        }
        if !vis.iter().all(|v| v.is_finite()) {
            return None;
        }
        let snapped = [edges[0].floor(), edges[1].floor(), edges[2].ceil(), edges[3].ceil()];
        if !can_tile_cache_bounds(snapped) {
            return None;
        }
        let layer_w = (snapped[2] - snapped[0]) as u32;
        let layer_h = (snapped[3] - snapped[1]) as u32;
        if layer_w == 0 || layer_h == 0 {
            return None;
        }
        let cols = layer_w.div_ceil(tile_size);
        let rows = layer_h.div_ceil(tile_size);
        let ix0 = vis[0].max(snapped[0]).min(snapped[2]);
        let iy0 = vis[1].max(snapped[1]).min(snapped[3]);
        let ix1 = vis[2].max(snapped[0]).min(snapped[2]);
        let iy1 = vis[3].max(snapped[1]).min(snapped[3]);
        let (col_start, col_end, row_start, row_end) = if ix1 <= ix0 || iy1 <= iy0 {
            (0, 0, 0, 0)
        } else {
            let lx0 = (ix0 - snapped[0]).floor().max(0.0) as u32;
            let ly0 = (iy0 - snapped[1]).floor().max(0.0) as u32;
            let lx1 = (ix1 - snapped[0]).ceil().max(0.0).min(layer_w as f32) as u32;
            let ly1 = (iy1 - snapped[1]).ceil().max(0.0).min(layer_h as f32) as u32;
            if lx1 <= lx0 || ly1 <= ly0 {
                (0, 0, 0, 0)
            } else {
                (lx0 / tile_size, lx1.div_ceil(tile_size).min(cols), ly0 / tile_size, ly1.div_ceil(tile_size).min(rows))
            }
        };
        Some(Self {
            origin: [snapped[0], snapped[1]],
            layer_size: [layer_w, layer_h],
            tile_size,
            #[cfg(test)]
            cols,
            #[cfg(test)]
            rows,
            col_start,
            col_end,
            row_start,
            row_end,
        })
    }

    /// Number of tiles intersecting `vis`.
    #[inline]
    pub(crate) fn visible_count(&self) -> usize {
        let vc = self.col_end.saturating_sub(self.col_start) as usize;
        let vr = self.row_end.saturating_sub(self.row_start) as usize;
        vc.saturating_mul(vr)
    }

    /// Window-space rect and 64-px bucket size for tile `(col, row)`.
    #[inline]
    pub(crate) fn placement(&self, col: u32, row: u32) -> TilePlacement {
        let tx0 = col.saturating_mul(self.tile_size);
        let ty0 = row.saturating_mul(self.tile_size);
        let tx1 = tx0.saturating_add(self.tile_size).min(self.layer_size[0]);
        let ty1 = ty0.saturating_add(self.tile_size).min(self.layer_size[1]);
        let tw = tx1.saturating_sub(tx0);
        let th = ty1.saturating_sub(ty0);
        let bucket = [tw.div_ceil(TILE_BUCKET) * TILE_BUCKET, th.div_ceil(TILE_BUCKET) * TILE_BUCKET];
        TilePlacement {
            col,
            row,
            rect: [self.origin[0] + tx0 as f32, self.origin[1] + ty0 as f32, tw as f32, th as f32],
            bucket,
        }
    }

    /// Iterates visible tiles in deterministic row-major order.
    pub(crate) fn visible_tiles(&self) -> impl Iterator<Item = TilePlacement> + '_ {
        (self.row_start..self.row_end)
            .flat_map(move |row| (self.col_start..self.col_end).map(move |col| self.placement(col, row)))
    }
}

/// Returns `true` when every visible tile in `grid` appears in sorted `sorted_coords`.
pub(crate) fn all_visible_tiles_resident(sorted_coords: &[u64], grid: &TileGrid) -> bool {
    if grid.visible_count() == 0 {
        return false;
    }
    let span = (grid.col_end - grid.col_start) as usize;
    for row in grid.row_start..grid.row_end {
        let first = pack_tile_coord(grid.col_start, row);
        let Ok(pos) = sorted_coords.binary_search(&first) else {
            return false;
        };
        if pos + span > sorted_coords.len() {
            return false;
        }
        for offset in 1..span {
            if sorted_coords[pos + offset] != first + offset as u64 {
                return false;
            }
        }
    }
    true
}

/// Checks whether every tile of `(node, sig)` intersecting `vis` is currently resident on the GPU.
pub(crate) fn tiled_cache_resident(
    map: &HashMap<u64, ResidentTileEntry>,
    node: u64,
    sig: u64,
    edges: [f32; 4],
    vis: [f32; 4],
) -> bool {
    let Some((res_sig, tile_size, res_size, coords)) = map.get(&node) else {
        return false;
    };
    if *res_sig != sig {
        return false;
    }
    let Some(grid) = TileGrid::compute(edges, vis, *tile_size) else {
        return false;
    };
    grid.layer_size == *res_size
        && grid.visible_count() <= MAX_VISIBLE_TILES_PER_LAYER
        && all_visible_tiles_resident(coords, &grid)
}

/// Lightweight descriptor of a retained tile for pure, device-free admission checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RetainedTileInfo {
    pub(crate) key: TileKey,
    pub(crate) tile_size: u32,
    pub(crate) layer_size: [u32; 2],
    pub(crate) content_size: [u32; 2],
    pub(crate) bytes: u64,
}

/// Pure admission decision for one oversized `El::cache` candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TileAdmission {
    Admit {
        bytes: u64,
        target_count: usize,
        #[cfg_attr(not(test), allow(dead_code))]
        hits: usize,
        #[cfg_attr(not(test), allow(dead_code))]
        misses: usize,
        complete: bool,
    },
    Fallback,
}

/// Evaluates whether a tiled candidate fits within `(remaining_bytes, remaining_targets)`.
///
/// Empty elided scopes (`has_contents == false`) never fabricate blank textures for missing tiles
/// and never reject already-resident hits under tight budgets (matching monolithic resident-hit
/// protection so the frame never flashes blank while `trim_retained_inner` evicts unclaimed
/// targets): if all visible tiles are resident and fit within the remaining budget,
/// `complete = true`; if only a subset is resident or the hits exceed
/// `(remaining_bytes, remaining_targets)`, those resident tiles still composite while
/// `complete = false` withholds residency so the next frame repaints; if zero tiles are resident,
/// returns [`TileAdmission::Fallback`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_tile_admission(
    node: u64,
    sig: u64,
    grid: &TileGrid,
    has_contents: bool,
    bpp: u64,
    retained: &[RetainedTileInfo],
    remaining_bytes: u64,
    remaining_targets: usize,
) -> TileAdmission {
    let vis_count = grid.visible_count();
    if vis_count == 0 || vis_count > MAX_VISIBLE_TILES_PER_LAYER || bpp == 0 {
        return TileAdmission::Fallback;
    }
    let mut bytes = 0u64;
    let mut hits = 0usize;
    let mut misses = 0usize;
    let mut complete = true;
    for tp in grid.visible_tiles() {
        let key = TileKey { node, sig, col: tp.col, row: tp.row };
        let want_size = [tp.rect[2] as u32, tp.rect[3] as u32];
        if let Some(info) = retained.iter().find(|r| {
            r.key == key
                && r.tile_size == grid.tile_size
                && r.layer_size == grid.layer_size
                && r.content_size == want_size
        }) {
            let Some(next) = bytes.checked_add(info.bytes) else {
                return TileAdmission::Fallback;
            };
            bytes = next;
            hits += 1;
        } else if has_contents {
            let tile_bytes = u64::from(tp.bucket[0])
                .checked_mul(u64::from(tp.bucket[1]))
                .and_then(|px| px.checked_mul(bpp));
            let Some(tb) = tile_bytes else {
                return TileAdmission::Fallback;
            };
            let Some(next) = bytes.checked_add(tb) else {
                return TileAdmission::Fallback;
            };
            bytes = next;
            misses += 1;
        } else {
            complete = false;
        }
    }
    let target_count = hits + misses;
    let over_budget = bytes > remaining_bytes || target_count > remaining_targets;
    if target_count == 0 || (has_contents && over_budget) {
        return TileAdmission::Fallback;
    }
    if over_budget {
        complete = false;
    }
    TileAdmission::Admit { bytes, target_count, hits, misses, complete }
}

/// Pure LRU eviction ordering over `(last_used, bytes)` entries used by unit tests.
#[cfg(test)]
pub(crate) fn plan_lru_evictions(entries: &[(u64, u64)], available_bytes: u64, max_count: usize) -> Vec<usize> {
    let mut alive: Vec<(usize, u64, u64)> = entries
        .iter()
        .enumerate()
        .map(|(i, &(used, bytes))| (i, used, bytes))
        .collect();
    let mut total: u64 = alive.iter().map(|e| e.2).fold(0u64, u64::saturating_add);
    let mut evicted = Vec::new();
    while total > available_bytes || alive.len() > max_count {
        let Some((pos, _)) = alive.iter().enumerate().min_by_key(|&(_, &(idx, used, _))| (used, idx)) else {
            break;
        };
        let (orig_idx, _, bytes) = alive.swap_remove(pos);
        total = total.saturating_sub(bytes);
        evicted.push(orig_idx);
    }
    evicted
}

/// One active tile bound to a tiled layer in the current frame.
pub(super) struct ActiveTile {
    pub(super) key: TileKey,
    pub(super) rect: [f32; 4],
    pub(super) needs_render: bool,
    /// Sorted, disjoint, coalesced drawable instance runs conservatively intersecting `rect`.
    /// Populated only for dirty tiles (`needs_render == true`).
    pub(super) visible_runs: Vec<Range<u32>>,
    pub(super) target: Target,
}

/// Active tiled backing for one `plan[layer_index]` entry in the current frame.
pub(super) struct ActiveTiledLayer {
    pub(super) layer_index: usize,
    pub(super) node: u64,
    pub(super) sig: u64,
    pub(super) tile_size: u32,
    pub(super) layer_size: [u32; 2],
    pub(super) complete: bool,
    pub(super) tiles: Vec<ActiveTile>,
}

/// One retained offscreen tile kept warm in the shared LRU pool.
pub(super) struct RetainedTile {
    pub(super) key: TileKey,
    pub(super) tile_size: u32,
    pub(super) layer_size: [u32; 2],
    pub(super) target: Target,
}

/// Per-renderer storage for active and retained tiled `El::cache` targets.
#[derive(Default)]
pub(super) struct TiledLayers {
    pub(super) active: Vec<ActiveTiledLayer>,
    pub(super) retained: Vec<RetainedTile>,
    pub(super) by_layer: Vec<Option<usize>>,
    #[cfg(test)]
    pub(super) drawn_instances: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    pub(super) disable_spatial_cull: bool,
}

impl TiledLayers {
    #[inline]
    pub(super) fn has_targets(&self) -> bool {
        !self.active.is_empty() || !self.retained.is_empty()
    }

    #[inline]
    pub(super) fn get(&self, layer_index: usize) -> Option<&ActiveTiledLayer> {
        let slot = self.by_layer.get(layer_index).copied().flatten()?;
        self.active.get(slot)
    }

    pub(super) fn clear(&mut self) {
        self.active.clear();
        self.retained.clear();
        self.by_layer.clear();
    }

    /// Moves all active tiles into the retained LRU pool at the start of `prepare_layers`.
    pub(super) fn park_active_to_retained(&mut self) {
        self.by_layer.clear();
        for layer in self.active.drain(..) {
            for tile in layer.tiles {
                self.retained.push(RetainedTile {
                    key: tile.key,
                    tile_size: layer.tile_size,
                    layer_size: layer.layer_size,
                    target: tile.target,
                });
            }
        }
    }

    pub(super) fn has_pending_renders(&self) -> bool {
        self.active.iter().any(|al| al.tiles.iter().any(|t| t.needs_render))
    }

    /// Evicts any active or retained tile whose cached raster sampled image atlas `page`,
    /// recycling its GPU texture into `spare`.
    pub(super) fn invalidate_for_image_page(&mut self, page: usize, spare: &mut Vec<Target>) {
        let mut i = 0;
        while i < self.retained.len() {
            if self.retained[i].target.cached_images.contains(&page) {
                let mut rt = self.retained.swap_remove(i);
                rt.target.cache = None;
                rt.target.clear_page_bindings();
                spare.push(rt.target);
            } else {
                i += 1;
            }
        }
        for al in &mut self.active {
            let mut j = 0;
            while j < al.tiles.len() {
                if al.tiles[j].target.cached_images.contains(&page) {
                    let mut tile = al.tiles.swap_remove(j);
                    tile.target.cache = None;
                    tile.target.clear_page_bindings();
                    spare.push(tile.target);
                } else {
                    j += 1;
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn all_targets(&self) -> impl Iterator<Item = &Target> {
        self.active
            .iter()
            .flat_map(|al| al.tiles.iter().map(|t| &t.target))
            .chain(self.retained.iter().map(|rt| &rt.target))
    }

    pub(super) fn all_targets_mut(&mut self) -> impl Iterator<Item = &mut Target> {
        self.active
            .iter_mut()
            .flat_map(|al| al.tiles.iter_mut().map(|t| &mut t.target))
            .chain(self.retained.iter_mut().map(|rt| &mut rt.target))
    }

    pub(super) fn active_targets_mut(&mut self) -> impl Iterator<Item = &mut Target> {
        self.active.iter_mut().flat_map(|al| al.tiles.iter_mut().map(|t| &mut t.target))
    }

    pub(super) fn active_bytes_and_count(&self) -> (u64, usize) {
        let mut bytes = 0u64;
        let mut count = 0usize;
        for al in &self.active {
            for tile in &al.tiles {
                bytes = bytes.saturating_add(Renderer::target_bytes(&tile.target));
                count += 1;
            }
        }
        (bytes, count)
    }

    pub(super) fn shrink_scratch(&mut self, plan_len: usize) {
        let keep = plan_len.max(64);
        if self.by_layer.capacity() > 2 * keep {
            self.by_layer.shrink_to(keep);
        }
    }
}

pub(super) struct TiledCandidate {
    pub(super) layer_index: usize,
    pub(super) node: u64,
    pub(super) sig: u64,
    pub(super) grid: TileGrid,
    pub(super) has_contents: bool,
    pub(super) complete: bool,
}

#[derive(Default)]
pub(super) struct TiledFramePlan {
    pub(super) accepted: Vec<TiledCandidate>,
    pub(super) rejected_nodes: Vec<u64>,
    pub(super) reserved_bytes: u64,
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

impl Layers {
    /// Drops any retained monolithic targets belonging to a `node` that is now backed by tiles,
    /// parking smaller textures into `spare` so tile allocations can reuse them or reclaim VRAM
    /// before `Planner::decide_with_target_cap` and `commit_tiled_layers` run.
    pub(in crate::render::layers) fn drop_monolithic_for_tiled(
        &mut self,
        accepted: &[TiledCandidate],
        spare_cap: u64,
    ) {
        if accepted.is_empty() || self.retained.is_empty() {
            return;
        }
        let mut idx = 0;
        while idx < self.retained.len() {
            let is_tiled = self.retained[idx]
                .cache
                .is_some_and(|(n, _)| accepted.iter().any(|c| c.node == n));
            if is_tiled {
                let evicted = self.retained.swap_remove(idx);
                self.park(evicted, spare_cap);
            } else {
                idx += 1;
            }
        }
    }
}

impl Renderer {
    fn count_accepted_tile_targets(&self, accepted: &[TiledCandidate]) -> usize {
        let mut total = 0usize;
        for cand in accepted {
            if cand.has_contents {
                total = total.saturating_add(cand.grid.visible_count());
            } else {
                for tp in cand.grid.visible_tiles() {
                    let key = TileKey { node: cand.node, sig: cand.sig, col: tp.col, row: tp.row };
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
    pub(in crate::render::layers) fn plan_over_budget_tiled_layers(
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
                        && l.cache
                            .is_some_and(|key| self.layers.retained.iter().any(|t| t.cache == Some(key)))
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
                    && self.layers.tiled.retained.iter().any(|rt| rt.key.node == node && rt.key.sig == sig)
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
                content_size: [rt.target.content_size[0] as u32, rt.target.content_size[1] as u32],
                bytes: Self::target_bytes(&rt.target),
            })
            .collect();

        // Mirror `Planner::decide_with_target_cap` Pass 1: reserve capacity for resident monolithic
        // hits first so already-resident monolithic caches never thrash or get routed to tiling.
        let mono_budget = budget.saturating_sub(out.reserved_bytes);
        let mono_target_limit = MAX_RETAINED_TARGETS.saturating_sub(reserved_oversized);
        let mut mono_active = 0u64;
        let mut mono_active_caches = 0usize;
        let mut mono_claimed = vec![false; self.layers.plan.len()];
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
            mono_claimed[index] = true;
            if !over {
                mono_active = mono_active.saturating_add(tb);
                mono_active_caches += 1;
            }
        }

        let mut used_bytes = out.reserved_bytes.saturating_add(mono_active);
        let mut used_count = oversized_targets.saturating_add(mono_active_caches);
        let mut reserved_targets = reserved_oversized;
        let mut skipped = vec![false; self.layers.plan.len()];

        // Mirror `Planner::decide_with_target_cap` Pass 2: cold monolithic layers that fit keep
        // monolithic backing and reserve their bytes; `<= max_dim` layers that exceed the remaining
        // monolithic byte budget (or elided layers with resident tiles) route to tiling.
        for (index, l) in self.layers.plan.iter().enumerate() {
            if mono_claimed[index] || out.accepted.iter().any(|c| c.layer_index == index) {
                continue;
            }
            let r = rect_of(l.edges);
            let parent_blocked = has_ancestor(l.parent, &self.layers.plan, |p| {
                skipped[p] || mono_claimed[p] || out.accepted.iter().any(|c| c.layer_index == p)
            });
            if l.planned == Planned::Hidden || r[2] == 0.0 || r[3] == 0.0 || parent_blocked {
                skipped[index] = true;
                continue;
            }
            if l.planned != Planned::Inline {
                continue;
            }
            let Some((node, sig)) = l.cache else { continue };
            let (bucket, w, h) = bucket_of(r);
            if w == 0 || h == 0 {
                skipped[index] = true;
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
                let has_warm_tiles =
                    retained_info.iter().any(|r| r.key.node == node && r.key.sig == sig);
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
                && scope_is_tileable(index, &self.layers.plan, &self.effects, self.surfaces.as_ref())
            {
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
                TileAdmission::Admit { bytes, target_count, complete, .. } => {
                    used_bytes = used_bytes.saturating_add(bytes);
                    used_count = used_count.saturating_add(target_count);
                    out.reserved_bytes = out.reserved_bytes.saturating_add(bytes.min(rem_bytes));
                    reserved_targets = reserved_targets.saturating_add(target_count.min(rem_targets));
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

/// Extra conservative device-pixel padding added around [`Instance::damage_quad_bounds`] and
/// [`Instance::clip`] when culling instances per dirty tile. Absorbs CPU-vs-GPU trig rounding on
/// rotated glyphs (matching [`Instance::pixel_bounds`]'s 1 px pad), `base_vs` float-order
/// differences, and the 0.5 px clip anti-aliasing ramp.
const TILE_CULL_PAD: f32 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum TileBounds {
    /// Conservative world-space AABB `[x0, y0, x1, y1]` (finite, `x0 < x1`, `y0 < y1`).
    Box([f32; 4]),
    /// Clipped-away or empty bounds: contributes zero pixels to any tile.
    Empty,
    /// Unknown/unbounded kind or non-finite bounds: must conservatively draw in every dirty tile.
    Unbounded,
}

/// Computes conservative world-space bounds for a non-scope [`Instance`] inside a tiled layer.
///
/// Uses [`Instance::damage_quad_bounds`] (covering drop-shadow `3σ + 1` blur bleed, soft edges,
/// borders, banded quads, and rotated glyphs) padded by [`TILE_CULL_PAD`] and intersected with
/// finite `inst.clip` (also padded by [`TILE_CULL_PAD`]). Returns [`TileBounds::Unbounded`] for
/// any unknown/unbounded kind or non-finite coordinate so no visible pixel is ever dropped.
#[inline]
pub(super) fn instance_tile_bounds(inst: &Instance) -> TileBounds {
    let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
        return TileBounds::Unbounded;
    };
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
        return TileBounds::Unbounded;
    }
    let mut bx0 = x0.min(x1) - TILE_CULL_PAD;
    let mut by0 = y0.min(y1) - TILE_CULL_PAD;
    let mut bx1 = x0.max(x1) + TILE_CULL_PAD;
    let mut by1 = y0.max(y1) + TILE_CULL_PAD;
    if !(bx0.is_finite() && by0.is_finite() && bx1.is_finite() && by1.is_finite()) {
        return TileBounds::Unbounded;
    }
    let c = inst.clip;
    if c[0].is_finite() && c[1].is_finite() && c[2].is_finite() && c[3].is_finite() {
        let cx0 = c[0] - TILE_CULL_PAD;
        let cy0 = c[1] - TILE_CULL_PAD;
        let cx1 = c[2] + TILE_CULL_PAD;
        let cy1 = c[3] + TILE_CULL_PAD;
        if cx0.is_finite() && cy0.is_finite() && cx1.is_finite() && cy1.is_finite() {
            bx0 = bx0.max(cx0);
            by0 = by0.max(cy0);
            bx1 = bx1.min(cx1);
            by1 = by1.min(cy1);
        }
    }
    if bx1 <= bx0 || by1 <= by0 {
        TileBounds::Empty
    } else {
        TileBounds::Box([bx0, by0, bx1, by1])
    }
}

#[inline]
pub(super) fn push_run_index(runs: &mut Vec<Range<u32>>, idx: u32) {
    if let Some(last) = runs.last_mut()
        && last.end == idx
    {
        last.end = idx + 1;
    } else {
        runs.push(idx..idx + 1);
    }
}

/// Returns `true` when sorted, disjoint `runs` contains at least one instance index in `range`.
#[inline]
pub(super) fn has_visible_in_range(runs: &[Range<u32>], range: &Range<u32>) -> bool {
    if range.is_empty() || runs.is_empty() {
        return false;
    }
    let first = runs.partition_point(|r| r.end <= range.start);
    runs.get(first).is_some_and(|r| r.start < range.end)
}

/// Visits every drawable instance index in `plan[layer_index]`'s interior (`begin + 1..end`) and
/// invokes `emit(dirty_idx, inst_idx)` for each dirty tile in `dirty_coords` whose bounds it
/// conservatively intersects, in a single `O(N)` pass preserving painter order.
///
/// Scope markers (`Kind::Layer` / `Kind::LayerEnd`) and non-inline (`Planned::Hidden`) nested
/// sublayers are omitted because `draw_tile_range` drives the inline scissor stack from `plan`
/// and submits only primitive subranges between markers.
pub(super) fn visit_dirty_tile_instances(
    instances: &[Instance],
    plan: &[Layer],
    layer_index: usize,
    grid: &TileGrid,
    dirty_coords: &[(u32, u32)],
    mut emit: impl FnMut(usize, u32),
) {
    let l = plan[layer_index];
    let range_start = l.begin.saturating_add(1);
    let range_end = l.end.min(instances.len() as u32);
    if range_start >= range_end || dirty_coords.is_empty() {
        return;
    }
    let vc = grid.col_end.saturating_sub(grid.col_start) as usize;
    let vr = grid.row_end.saturating_sub(grid.row_start) as usize;
    let grid_cells = vc.saturating_mul(vr);
    if grid_cells == 0 {
        return;
    }
    if grid_cells > MAX_VISIBLE_TILES_PER_LAYER {
        for idx in range_start..range_end {
            if !matches!(instances[idx as usize].kind(), Some(Kind::Layer | Kind::LayerEnd)) {
                for d in 0..dirty_coords.len() {
                    emit(d, idx);
                }
            }
        }
        return;
    }

    let mut cell_to_dirty = [u16::MAX; MAX_VISIBLE_TILES_PER_LAYER];
    let mut active_dirty = [0u16; MAX_VISIBLE_TILES_PER_LAYER];
    let mut active_count = 0usize;
    for (dirty_idx, &(col, row)) in dirty_coords.iter().enumerate() {
        let Some(dc) = col.checked_sub(grid.col_start) else { continue };
        let Some(dr) = row.checked_sub(grid.row_start) else { continue };
        if (dc as usize) < vc && (dr as usize) < vr && active_count < active_dirty.len() {
            let cell = (dr as usize) * vc + (dc as usize);
            cell_to_dirty[cell] = dirty_idx as u16;
            active_dirty[active_count] = dirty_idx as u16;
            active_count += 1;
        }
    }
    if active_count == 0 {
        return;
    }

    let ts = grid.tile_size;
    let ts_f = ts as f32;
    let [ox, oy] = grid.origin;
    let max_local_x = (grid.col_end * ts).min(grid.layer_size[0]) as f32;
    let max_local_y = (grid.row_end * ts).min(grid.layer_size[1]) as f32;
    let vis_min_x = ox + (grid.col_start * ts) as f32;
    let vis_max_x = ox + max_local_x;
    let vis_min_y = oy + (grid.row_start * ts) as f32;
    let vis_max_y = oy + max_local_y;

    let mut plan_idx = layer_index + 1;
    let mut idx = range_start;
    while idx < range_end {
        while plan_idx < plan.len() && plan[plan_idx].begin < idx {
            plan_idx += 1;
        }
        if let Some(child) = plan.get(plan_idx)
            && child.begin == idx
        {
            plan_idx += 1;
            if child.planned != Planned::Inline {
                idx = child.end.saturating_add(1).min(range_end);
                continue;
            }
            idx += 1;
            continue;
        }
        let inst = &instances[idx as usize];
        if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) {
            idx += 1;
            continue;
        }
        match instance_tile_bounds(inst) {
            TileBounds::Empty => {}
            TileBounds::Unbounded => {
                for &d in &active_dirty[..active_count] {
                    emit(d as usize, idx);
                }
            }
            TileBounds::Box([bx0, by0, bx1, by1]) => {
                if bx1 > vis_min_x && bx0 < vis_max_x && by1 > vis_min_y && by0 < vis_max_y {
                    let c0 = (((bx0 - ox).max(0.0) / ts_f).floor() as u32).max(grid.col_start);
                    let c1 = (((bx1 - ox).min(max_local_x) / ts_f).ceil() as u32)
                        .max(c0.saturating_add(1))
                        .min(grid.col_end);
                    let r0 = (((by0 - oy).max(0.0) / ts_f).floor() as u32).max(grid.row_start);
                    let r1 = (((by1 - oy).min(max_local_y) / ts_f).ceil() as u32)
                        .max(r0.saturating_add(1))
                        .min(grid.row_end);
                    if c0 < c1 && r0 < r1 {
                        for r in r0..r1 {
                            let row_base = (r - grid.row_start) as usize * vc;
                            for c in c0..c1 {
                                let d = cell_to_dirty[row_base + (c - grid.col_start) as usize];
                                if d != u16::MAX {
                                    emit(d as usize, idx);
                                }
                            }
                        }
                    }
                }
            }
        }
        idx += 1;
    }
}

#[cfg(test)]
pub(super) fn compute_dirty_tile_runs(
    instances: &[Instance],
    plan: &[Layer],
    layer_index: usize,
    grid: &TileGrid,
    dirty_coords: &[(u32, u32)],
) -> Vec<Vec<Range<u32>>> {
    let mut out = vec![Vec::new(); dirty_coords.len()];
    visit_dirty_tile_instances(instances, plan, layer_index, grid, dirty_coords, |d, idx| {
        push_run_index(&mut out[d], idx);
    });
    out
}
