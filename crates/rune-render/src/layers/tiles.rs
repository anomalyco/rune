//! Viewport-culled tiled backing for oversized or over-budget `El::cache` layers.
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

use std::num::NonZeroU32;
use std::ops::Range;

use super::{Layers, Renderer, Target};

pub mod cull;
pub mod grid;
pub use grid::*;
pub mod gpu;
mod over_budget;
pub use cull::*;
pub use gpu::scope_is_tileable;

/// Edge length of one square `El::cache` tile in device pixels (multiple of 64 px bucket).
pub const CACHE_TILE_SIZE: u32 = 512;
/// Maximum width or height (device pixels) eligible for tiled `El::cache` backing.
/// Safely inside `NO_CLIP` (`±1e6`) and IEEE 754 `f32` exact integer range (`2^24`).
pub const MAX_TILED_CACHE_DIM: u32 = 1 << 18;
/// Maximum absolute coordinate (device pixels) eligible for tiled `El::cache` backing so every
/// tile edge `origin + col * tile_size` is bit-exact in `f32` and unclipped by `NO_CLIP`.
pub const MAX_TILED_COORD: f32 = (1u32 << 19) as f32;
/// Hard cap on visible tiles for a single layer in one frame.
pub const MAX_VISIBLE_TILES_PER_LAYER: usize = 256;
/// Allocation bucket quantum matching `plan::BUCKET`.
const TILE_BUCKET: u32 = 64;

/// Lightweight descriptor of a retained tile for pure, device-free admission checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetainedTileInfo {
    pub key: TileKey,
    pub tile_size: u32,
    pub layer_size: [u32; 2],
    pub content_size: [u32; 2],
    pub bytes: u64,
}

/// Pure admission decision for one oversized `El::cache` candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileAdmission {
    Admit {
        bytes: u64,
        target_count: usize,
        #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
        hits: usize,
        #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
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
pub fn evaluate_tile_admission(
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
        let key = TileKey {
            node,
            sig,
            col: tp.col,
            row: tp.row,
        };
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
    TileAdmission::Admit {
        bytes,
        target_count,
        hits,
        misses,
        complete,
    }
}

/// Pure LRU eviction ordering over `(last_used, bytes)` entries used by unit tests.
#[cfg(any(test, feature = "test-hooks"))]
pub fn plan_lru_evictions(
    entries: &[(u64, u64)],
    available_bytes: u64,
    max_count: usize,
) -> Vec<usize> {
    let mut alive: Vec<(usize, u64, u64)> = entries
        .iter()
        .enumerate()
        .map(|(i, &(used, bytes))| (i, used, bytes))
        .collect();
    let mut total: u64 = alive.iter().map(|e| e.2).fold(0u64, u64::saturating_add);
    let mut evicted = Vec::new();
    while total > available_bytes || alive.len() > max_count {
        let Some((pos, _)) = alive
            .iter()
            .enumerate()
            .min_by_key(|&(_, &(idx, used, _))| (used, idx))
        else {
            break;
        };
        let (orig_idx, _, bytes) = alive.swap_remove(pos);
        total = total.saturating_sub(bytes);
        evicted.push(orig_idx);
    }
    evicted
}

/// One active tile bound to a tiled layer in the current frame.
pub struct ActiveTile {
    pub key: TileKey,
    pub rect: [f32; 4],
    pub needs_render: bool,
    /// Sorted, disjoint, coalesced drawable instance runs conservatively intersecting `rect`.
    /// Populated only for dirty tiles (`needs_render == true`); frozen to `Box<[_]>` so clean
    /// tiles pay 16 B with zero heap allocation and dirty tiles carry zero slack capacity.
    pub visible_runs: Box<[Range<u32>]>,
    pub target: Target,
}

/// Active tiled backing for one `plan[layer_index]` entry in the current frame.
pub struct ActiveTiledLayer {
    pub layer_index: usize,
    pub node: u64,
    pub sig: u64,
    pub tile_size: u32,
    pub layer_size: [u32; 2],
    pub complete: bool,
    pub tiles: Vec<ActiveTile>,
}

/// One retained offscreen tile kept warm in the shared LRU pool.
pub struct RetainedTile {
    pub key: TileKey,
    pub tile_size: u32,
    pub layer_size: [u32; 2],
    pub target: Target,
}

/// Per-renderer storage for active and retained tiled `El::cache` targets.
#[derive(Default)]
pub struct TiledLayers {
    pub active: Vec<ActiveTiledLayer>,
    pub retained: Vec<RetainedTile>,
    /// 1-based `active` index per layer slot (`Option<NonZeroU32>` = 4 B/entry vs 16 B `Option<usize>`).
    pub by_layer: Vec<Option<NonZeroU32>>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub drawn_instances: std::sync::atomic::AtomicU64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub disable_spatial_cull: bool,
}

impl TiledLayers {
    #[inline]
    pub fn has_targets(&self) -> bool {
        !self.active.is_empty() || !self.retained.is_empty()
    }

    #[inline]
    pub fn get(&self, layer_index: usize) -> Option<&ActiveTiledLayer> {
        let slot = self.by_layer.get(layer_index).copied().flatten()?.get() as usize - 1;
        self.active.get(slot)
    }

    pub fn clear(&mut self) {
        self.active.clear();
        self.retained.clear();
        self.by_layer.clear();
    }

    /// Moves all active tiles into the retained LRU pool at the start of `prepare_layers`.
    pub fn park_active_to_retained(&mut self) {
        self.by_layer.clear();
        // One reservation for every parked tile instead of regrowing `retained` push by push.
        self.retained.reserve(self.active.iter().map(|layer| layer.tiles.len()).sum());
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

    pub fn has_pending_renders(&self) -> bool {
        self.active
            .iter()
            .any(|al| al.tiles.iter().any(|t| t.needs_render))
    }

    /// Drops any active tile whose cached raster sampled an image atlas page (used when
    /// `Renderer::give_back(true)` or `Layers::clear_images` clears all GPU image textures),
    /// drops emptied active layers (rebuilding `by_layer`), marks partially evicted layers
    /// incomplete, and removes affected node IDs from `resident` when provided.
    pub fn evict_image_backed_active(
        &mut self,
        mut resident: Option<&mut std::collections::HashMap<u64, u64>>,
    ) -> bool {
        let mut evicted = false;
        let mut removed_layer = false;
        self.active.retain_mut(|al| {
            let before = al.tiles.len();
            al.tiles.retain(|tile| tile.target.cached_images.is_empty());
            if al.tiles.len() != before {
                al.complete = false;
                if let Some(res) = resident.as_deref_mut() {
                    res.remove(&al.node);
                }
                evicted = true;
            }
            let keep = !al.tiles.is_empty();
            if !keep {
                removed_layer = true;
            }
            keep
        });
        if removed_layer {
            self.by_layer.fill(None);
            for (idx, al) in self.active.iter().enumerate() {
                if let Some(slot) = self.by_layer.get_mut(al.layer_index) {
                    *slot = NonZeroU32::new((idx + 1) as u32);
                }
            }
        }
        evicted
    }

    /// Evicts any active or retained tile whose cached raster sampled image atlas `page`,
    /// recycling its GPU texture into `spare`.
    pub fn invalidate_for_image_page(&mut self, page: usize, spare: &mut Vec<Target>) {
        let mut i = 0;
        while i < self.retained.len() {
            if self.retained[i].target.cached_images.contains(&page) {
                let mut rt = self.retained.swap_remove(i);
                rt.target.recycle();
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
                    tile.target.recycle();
                    spare.push(tile.target);
                } else {
                    j += 1;
                }
            }
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn all_targets(&self) -> impl Iterator<Item = &Target> {
        self.active
            .iter()
            .flat_map(|al| al.tiles.iter().map(|t| &t.target))
            .chain(self.retained.iter().map(|rt| &rt.target))
    }

    pub fn all_targets_mut(&mut self) -> impl Iterator<Item = &mut Target> {
        self.active
            .iter_mut()
            .flat_map(|al| al.tiles.iter_mut().map(|t| &mut t.target))
            .chain(self.retained.iter_mut().map(|rt| &mut rt.target))
    }

    pub fn active_targets_mut(&mut self) -> impl Iterator<Item = &mut Target> {
        self.active
            .iter_mut()
            .flat_map(|al| al.tiles.iter_mut().map(|t| &mut t.target))
    }

    pub fn active_bytes_and_count(&self) -> (u64, usize) {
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

    pub fn shrink_scratch(&mut self, plan_len: usize) {
        let keep = plan_len.max(64);
        if self.by_layer.capacity() > 2 * keep {
            self.by_layer.shrink_to(keep);
        }
    }
}

pub struct TiledCandidate {
    pub layer_index: usize,
    pub node: u64,
    pub sig: u64,
    pub grid: TileGrid,
    pub has_contents: bool,
    pub complete: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<TileKey>() <= 24);
    assert!(std::mem::size_of::<TilePlacement>() <= 32);
    assert!(std::mem::size_of::<RetainedTileInfo>() <= 56);
    #[cfg(not(any(test, feature = "test-hooks")))]
    assert!(std::mem::size_of::<TiledCandidate>() <= 64);
    #[cfg(any(test, feature = "test-hooks"))]
    assert!(std::mem::size_of::<TiledCandidate>() <= 72);
};

#[derive(Default)]
pub struct TiledFramePlan {
    pub accepted: Vec<TiledCandidate>,
    pub rejected_nodes: Vec<u64>,
    pub reserved_bytes: u64,
}

impl Layers {
    /// Drops any retained monolithic targets belonging to a `node` that is now backed by tiles,
    /// parking smaller textures into `spare` so tile allocations can reuse them or reclaim VRAM
    /// before `Planner::decide_with_target_cap` and `commit_tiled_layers` run.
    pub fn drop_monolithic_for_tiled(&mut self, accepted: &[TiledCandidate], spare_cap: u64) {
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
