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

use rune_core::{FxHashSet, HashMap};
use std::collections::hash_map::Entry;
use std::num::NonZeroU32;
use std::ops::Range;

use super::fx_ext::LayersFxExt as _;
use super::{Layers, Renderer, Target};

pub mod cull;
pub mod grid;
pub use grid::*;
pub mod gpu;
pub(crate) mod over_budget;
mod resize;
#[cfg(test)]
mod tests;
pub use cull::*;
pub use gpu::scope_is_tileable;

pub use rune_paint::subtree_capture::{
    CACHE_TILE_SIZE, MAX_TILED_CACHE_DIM, MAX_TILED_COORD, MAX_VISIBLE_TILES_PER_LAYER,
};
/// Maximum pooled `Vec<u64>` coord buffers kept across frames for `sync_resident_cache_tiles`.
const MAX_RESIDENT_COORD_POOL: usize = 16;
/// Capacity ceiling per pooled coord buffer retained after an unusually wide tile burst.
const MAX_RESIDENT_COORD_CAP: usize = MAX_VISIBLE_TILES_PER_LAYER;
/// Pool count and per-buffer capacity ceilings for recycled dirty-tile `visible_runs` buffers.
const MAX_VISIBLE_RUNS_POOL: usize = MAX_VISIBLE_TILES_PER_LAYER;
const MAX_VISIBLE_RUNS_CAP: usize = 128;
/// `TiledLayers::layer_flags` bit marking a layer slot accepted for tiled backing.
const LAYER_TILED_ACCEPTED: u8 = 1 << 2;
/// Retained-tile count above which pooled lookup slices sort by `(node, sig, row, col, index)`.
const RETAINED_SORT_THRESHOLD: usize = 8;
/// Combined active + retained count above which `sync_resident_tiles` indexes node IDs.
const SYNC_NODE_INDEX_THRESHOLD: usize = 16;

#[inline]
fn sort_dedup_u64(v: &mut Vec<u64>) {
    if v.len() > 1 { rune_core::sort::sort_u64(v); v.dedup(); }
}

#[inline]
fn target_is_reusable(t: &Target) -> bool {
    t.stands_for.is_none()
        && t.texture.mip_level_count() == 1
        && !t.encode_sync.has_unsubmitted()
        && !t.encode_sync.has_unsubmitted_readers()
}

fn take_coord_buf(pool: &mut Vec<Vec<u64>>, min_cap: usize) -> Vec<u64> {
    if let Some(pos) = pool.iter().position(|v| v.capacity() >= min_cap) {
        return pool.swap_remove(pos);
    }
    if let Some(mut buf) = pool.pop() {
        buf.reserve(min_cap);
        return buf;
    }
    Vec::with_capacity(min_cap)
}

fn recycle_buf<T>(pool: &mut Vec<Vec<T>>, mut buf: Vec<T>, max_pool: usize, max_cap: usize) {
    if buf.capacity() == 0 || pool.len() >= max_pool { return; }
    buf.clear();
    if buf.capacity() > max_cap * 2 { buf.shrink_to(max_cap); }
    pool.push(buf);
}

fn recycle_coord_buf(pool: &mut Vec<Vec<u64>>, buf: Vec<u64>) {
    recycle_buf(pool, buf, MAX_RESIDENT_COORD_POOL, MAX_RESIDENT_COORD_CAP);
}

fn recycle_runs_buf(pool: &mut Vec<Vec<Range<u32>>>, buf: Vec<Range<u32>>) {
    recycle_buf(pool, buf, MAX_VISIBLE_RUNS_POOL, MAX_VISIBLE_RUNS_CAP);
}

/// Lightweight descriptor of a retained tile for pure, device-free admission checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetainedTileInfo {
    pub key: TileKey,
    pub tile_size: u32,
    pub layer_size: [u32; 2],
    pub content_size: [u32; 2],
    pub bytes: u64,
}

#[derive(Clone, Copy)]
struct RetainedTileSlot { info: RetainedTileInfo, index: usize }

struct TileAdmissionQuery<'a> {
    node: u64, sig: u64, grid: &'a TileGrid, has_contents: bool,
    bpp: u64, remaining_bytes: u64, remaining_targets: usize,
}

#[inline] const fn tile_key_order(k: TileKey) -> (u64, u64, u32, u32) { (k.node, k.sig, k.row, k.col) }
#[inline] fn info_ref(r: &RetainedTileInfo) -> &RetainedTileInfo { r }
#[inline] fn slot_info(s: &RetainedTileSlot) -> &RetainedTileInfo { &s.info }

#[inline]
fn retained_has_node(retained: &[RetainedTileSlot], node: u64) -> bool {
    if retained.len() <= RETAINED_SORT_THRESHOLD {
        return retained.iter().any(|s| s.info.key.node == node);
    }
    let idx = retained.partition_point(|s| s.info.key.node < node);
    retained.get(idx).is_some_and(|s| s.info.key.node == node)
}

#[inline]
fn retained_has_node_sig(retained: &[RetainedTileSlot], node: u64, sig: u64) -> bool {
    if retained.len() <= RETAINED_SORT_THRESHOLD {
        return retained.iter().any(|s| s.info.key.node == node && s.info.key.sig == sig);
    }
    let idx = retained.partition_point(|s| (s.info.key.node, s.info.key.sig) < (node, sig));
    retained.get(idx).is_some_and(|s| s.info.key.node == node && s.info.key.sig == sig)
}

#[inline]
fn retained_has_tile(retained: &[RetainedTileSlot], key: TileKey, grid: &TileGrid, want: [u32; 2]) -> bool {
    find_retained_bytes(retained, retained.len() > RETAINED_SORT_THRESHOLD, key, grid, want, slot_info).is_some()
}

#[inline]
fn find_retained_bytes<T>(
    retained: &[T], sorted: bool, key: TileKey, grid: &TileGrid, want: [u32; 2],
    info_of: fn(&T) -> &RetainedTileInfo,
) -> Option<u64> {
    let ok = |r: &RetainedTileInfo| {
        r.key == key && r.tile_size == grid.tile_size && r.layer_size == grid.layer_size && r.content_size == want
    };
    if !sorted { return retained.iter().map(info_of).find(|r| ok(r)).map(|r| r.bytes); }
    let target = tile_key_order(key);
    let start = retained.partition_point(|item| tile_key_order(info_of(item).key) < target);
    for item in &retained[start..] {
        let r = info_of(item);
        if tile_key_order(r.key) != target { break; }
        if ok(r) { return Some(r.bytes); }
    }
    None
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
    let sorted = retained.len() > RETAINED_SORT_THRESHOLD
        && retained.is_sorted_by_key(|r| tile_key_order(r.key));
    let q = TileAdmissionQuery { node, sig, grid, has_contents, bpp, remaining_bytes, remaining_targets };
    evaluate_tile_admission_inner(&q, &|key, want| find_retained_bytes(retained, sorted, key, grid, want, info_ref))
}

fn evaluate_tile_admission_slots(q: &TileAdmissionQuery<'_>, retained: &[RetainedTileSlot]) -> TileAdmission {
    let sorted = retained.len() > RETAINED_SORT_THRESHOLD;
    evaluate_tile_admission_inner(q, &|key, want| find_retained_bytes(retained, sorted, key, q.grid, want, slot_info))
}

fn evaluate_tile_admission_inner(
    q: &TileAdmissionQuery<'_>,
    find_hit: &dyn Fn(TileKey, [u32; 2]) -> Option<u64>,
) -> TileAdmission {
    let vis_count = q.grid.visible_count();
    if vis_count == 0 || vis_count > MAX_VISIBLE_TILES_PER_LAYER || q.bpp == 0 {
        return TileAdmission::Fallback;
    }
    let (mut bytes, mut hits, mut misses, mut complete) = (0u64, 0usize, 0usize, true);
    for tp in q.grid.visible_tiles() {
        let key = TileKey { node: q.node, sig: q.sig, col: tp.col, row: tp.row };
        let want_size = [tp.rect[2] as u32, tp.rect[3] as u32];
        if let Some(hit_bytes) = find_hit(key, want_size) {
            let Some(next) = bytes.checked_add(hit_bytes) else { return TileAdmission::Fallback; };
            bytes = next;
            hits += 1;
        } else if q.has_contents {
            let tile_bytes = u64::from(tp.bucket[0]).checked_mul(u64::from(tp.bucket[1])).and_then(|px| px.checked_mul(q.bpp));
            let Some(next) = tile_bytes.and_then(|tb| bytes.checked_add(tb)) else { return TileAdmission::Fallback; };
            bytes = next;
            misses += 1;
        } else {
            complete = false;
        }
    }
    let target_count = hits + misses;
    let over_budget = bytes > q.remaining_bytes || target_count > q.remaining_targets;
    if target_count == 0 || (q.has_contents && over_budget) { return TileAdmission::Fallback; }
    if over_budget { complete = false; }
    TileAdmission::Admit { bytes, target_count, hits, misses, complete }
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
    /// Populated only for dirty tiles (`needs_render == true`); clean tiles stay empty (0 B heap)
    /// and dirty-tile buffers recycle back into `TiledLayers::visible_runs_pool` on park.
    pub visible_runs: Vec<Range<u32>>,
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

impl ActiveTiledLayer {
    #[inline]
    pub(crate) fn has_confirmed_tiles(&self) -> bool {
        self.complete && self.tiles.iter().any(|t| t.target.encode_sync.is_confirmed())
    }
    #[inline]
    pub(crate) fn has_stale_image(&self) -> bool { self.tiles.iter().any(|t| t.target.image_invalidated) }
}

impl RetainedTile {
    #[inline]
    pub(crate) fn is_confirmed(&self) -> bool {
        self.target.encode_sync.is_confirmed()
    }
}

struct StagedTiled { cand: TiledCandidate, tiles: Vec<ActiveTile>, missing: Range<usize> }

/// Per-renderer storage for active and retained tiled `El::cache` targets.
#[derive(Default)]
pub struct TiledLayers {
    pub active: Vec<ActiveTiledLayer>,
    pub retained: Vec<RetainedTile>,
    /// 1-based `active` index per layer slot (`Option<NonZeroU32>` = 4 B/entry vs 16 B `Option<usize>`).
    pub by_layer: Vec<Option<NonZeroU32>>,
    /// Reusable `Vec<u64>` coord buffers recycled from `Atlas::resident_cache_tiles` so
    /// `sync_resident_cache_tiles` avoids per-frame heap allocations at 160 Hz.
    resident_coords_pool: Vec<Vec<u64>>,
    /// Pooled `visible_runs` buffers (also used as dirty-tile cull scratch) and commit scratch.
    visible_runs_pool: Vec<Vec<Range<u32>>>,
    recycled_scratch: Vec<Target>,
    staged_scratch: Vec<StagedTiled>,
    missing_scratch: Vec<TilePlacement>,
    /// Pooled planning, commit-lookup, and `sync_resident_tiles` scratch buffers.
    retained_info: Vec<RetainedTileSlot>,
    layer_flags: Vec<u8>,
    retained_taken: Vec<bool>,
    accepted_nodes: FxHashSet<u64>,
    retained_keys: FxHashSet<(u64, u64)>,
    sync_incomplete: Vec<u64>,
    sync_keep: Vec<u64>,
    resize: resize::TileResizeTracker,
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
        self.resident_coords_pool.clear();
        self.visible_runs_pool.clear();
        self.recycled_scratch.clear();
        self.staged_scratch.clear();
        self.missing_scratch.clear();
        self.retained_info.clear();
        self.layer_flags.clear();
        self.retained_taken.clear();
        self.accepted_nodes.clear();
        self.retained_keys.clear();
        self.sync_incomplete.clear();
        self.sync_keep.clear();
        self.resize.clear();
    }

    fn fill_retained_info(&mut self, with_metrics: bool) {
        self.retained_info.clear();
        self.retained_info.reserve(self.retained.len());
        for (index, rt) in self.retained.iter().enumerate() {
            if !rt.is_confirmed() { continue; }
            let (content_size, bytes) = if with_metrics {
                ([rt.target.content_size[0] as u32, rt.target.content_size[1] as u32], Renderer::target_bytes(&rt.target))
            } else { ([0, 0], 0) };
            self.retained_info.push(RetainedTileSlot {
                info: RetainedTileInfo { key: rt.key, tile_size: rt.tile_size, layer_size: rt.layer_size, content_size, bytes },
                index,
            });
        }
        if self.retained_info.len() > RETAINED_SORT_THRESHOLD {
            rune_core::sort::small_sort_unstable_by(&mut self.retained_info, |a, b| {
                (tile_key_order(a.info.key), a.index) < (tile_key_order(b.info.key), b.index)
            });
        }
    }

    fn prepare_retained_lookup(&mut self) -> bool {
        self.retained_taken.clear();
        if self.retained.len() <= RETAINED_SORT_THRESHOLD { self.retained_info.clear(); return false; }
        self.fill_retained_info(false);
        self.retained_taken.resize(self.retained_info.len(), false);
        self.retained_info.len() > RETAINED_SORT_THRESHOLD
    }

    fn take_retained_tile(
        &mut self, indexed: bool, key: TileKey, tile_size: u32, layer_size: [u32; 2], want: [f32; 2],
    ) -> Option<Target> {
        let matches = |rt: &RetainedTile| rt.is_confirmed() && rt.key == key
            && rt.tile_size == tile_size && rt.layer_size == layer_size && rt.target.content_size == want;
        if !indexed {
            let pos = self.retained.iter().position(matches)?;
            return Some(self.retained.swap_remove(pos).target);
        }
        let target = tile_key_order(key);
        let start = self.retained_info.partition_point(|s| tile_key_order(s.info.key) < target);
        let mut best: Option<(usize, usize)> = None;
        for (offset, slot) in self.retained_info[start..].iter().enumerate() {
            if tile_key_order(slot.info.key) != target { break; }
            let info_idx = start + offset;
            if !self.retained_taken[info_idx] && matches(&self.retained[slot.index])
                && best.is_none_or(|(_, bp)| slot.index < bp)
            {
                best = Some((info_idx, slot.index));
            }
        }
        let (info_idx, pos) = best?;
        self.retained_taken[info_idx] = true;
        let out = self.retained.swap_remove(pos).target;
        let last = self.retained.len();
        if pos != last && self.retained[pos].is_confirmed() {
            let moved = tile_key_order(self.retained[pos].key);
            let mstart = self.retained_info.partition_point(|s| tile_key_order(s.info.key) < moved);
            for (offset, slot) in self.retained_info[mstart..].iter_mut().enumerate() {
                if tile_key_order(slot.info.key) != moved { break; }
                if !self.retained_taken[mstart + offset] && slot.index == last { slot.index = pos; break; }
            }
        }
        Some(out)
    }

    #[inline]
    pub(crate) fn has_deferred_resize(&self) -> bool {
        self.resize.has_deferred()
    }

    #[inline]
    pub(crate) fn begin_resize_frame(&mut self, frame_seq: u64) -> u64 {
        let seq = self.resize.next_frame_seq(frame_seq);
        self.resize.begin_frame(seq);
        seq
    }

    #[inline]
    pub(crate) fn tick_kept_frame(&mut self, frame_seq: u64) -> u64 {
        let seq = self.resize.next_frame_seq(frame_seq);
        self.resize.tick_kept_frame(seq);
        seq
    }

    #[inline]
    pub(crate) fn clear_resize_flight(&mut self) {
        self.resize.clear();
    }

    #[inline]
    pub(crate) fn resize_heap_bytes(&self) -> usize {
        self.resize.heap_bytes()
    }

    /// Parks confirmed active tiles and advances resize-flight tracking to monotonic `frame_seq`.
    #[inline]
    pub(crate) fn park_active_to_retained_at(&mut self, frame_seq: u64) -> u64 {
        self.park_active_to_retained();
        self.begin_resize_frame(frame_seq)
    }

    /// Moves confirmed active tiles into the retained LRU pool at the start of `prepare_layers`.
    ///
    /// Tiles whose recorded render pass has not been confirmed through `Renderer::before_submit`
    /// (for example after a prepare-only frame, a dropped or held unsubmitted encoder, or an
    /// out-of-order overwrite) are dropped instead of retained so unrendered blank textures can
    /// never be matched as cache hits or advertised as resident.
    pub fn park_active_to_retained(&mut self) {
        self.by_layer.clear();
        self.retained.retain(|rt| rt.is_confirmed() && rt.target.cache.is_some());
        let confirmed: usize = self
            .active
            .iter()
            .map(|layer| {
                layer
                    .tiles
                    .iter()
                    .filter(|tile| tile.target.encode_sync.is_confirmed())
                    .count()
            })
            .sum();
        // One reservation for every confirmed parked tile instead of regrowing `retained` push by push.
        self.retained.reserve(confirmed);
        let (active, retained, runs_pool) = (&mut self.active, &mut self.retained, &mut self.visible_runs_pool);
        for layer in active.drain(..) {
            for tile in layer.tiles {
                recycle_runs_buf(runs_pool, tile.visible_runs);
                if !tile.target.encode_sync.is_confirmed() || tile.target.cache.is_none() {
                    continue;
                }
                retained.push(RetainedTile {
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
        mut resident: Option<&mut HashMap<u64, u64>>,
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
    pub(crate) fn mark_image_invalidated(&mut self, matches: &mut impl FnMut(&Target) -> bool) -> bool {
        let mut any = false;
        for rt in &mut self.retained {
            if matches(&rt.target) { rt.target.image_invalidated = true; any = true; }
        }
        for al in &mut self.active {
            for tile in &mut al.tiles {
                if matches(&tile.target) { tile.target.image_invalidated = true; any = true; }
            }
        }
        any
    }

    pub(crate) fn purge_invalidated(&mut self, is_elided: &impl Fn((u64, u64)) -> bool, evicted: &mut Vec<Target>) -> bool {
        let mut kept_stale = false;
        let mut i = 0;
        while i < self.retained.len() {
            if !self.retained[i].target.image_invalidated {
                i += 1;
                continue;
            }
            let key = (self.retained[i].key.node, self.retained[i].key.sig);
            if is_elided(key) {
                self.retained[i].target.cache = None;
                kept_stale = true;
                i += 1;
            } else {
                let rt = self.retained.swap_remove(i);
                if target_is_reusable(&rt.target) { evicted.push(rt.target); }
            }
        }
        kept_stale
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

    fn sync_resident_tiles(&mut self, out: &mut HashMap<u64, ResidentTileEntry>) {
        let active = &self.active;
        let retained = &self.retained;
        let pool = &mut self.resident_coords_pool;
        if active.is_empty() && retained.is_empty() {
            if !out.is_empty() {
                for (_, (_, _, _, coords)) in out.drain() {
                    recycle_coord_buf(pool, coords);
                }
            }
            return;
        }
        let use_index = active.len().saturating_add(retained.len()) > SYNC_NODE_INDEX_THRESHOLD;
        let (incomplete_buf, keep_buf) = (&mut self.sync_incomplete, &mut self.sync_keep);
        incomplete_buf.clear();
        keep_buf.clear();
        if use_index {
            for al in active { if !al.complete { incomplete_buf.push(al.node); } }
            sort_dedup_u64(incomplete_buf);
        }
        let incomplete: &[u64] = incomplete_buf;
        let is_incomplete = |node: u64| if use_index { incomplete.binary_search(&node).is_ok() }
            else { active.iter().any(|al| al.node == node && !al.complete) };
        // Clear surviving entries in place and recycle stale entries into `pool` before inserting
        // so replacement nodes reuse freed `Vec<u64>` capacity in the same frame.
        if !out.is_empty() {
            if use_index {
                for al in active { if al.has_confirmed_tiles() && !al.has_stale_image() { keep_buf.push(al.node); } }
                for rt in retained { if rt.is_confirmed() && !rt.target.image_invalidated && !is_incomplete(rt.key.node) { keep_buf.push(rt.key.node); } }
                sort_dedup_u64(keep_buf);
            }
            let keep_nodes: &[u64] = keep_buf;
            out.retain(|&node, (_, _, _, coords)| {
                coords.clear();
                let keep = if use_index { keep_nodes.binary_search(&node).is_ok() } else {
                    active.iter().any(|al| al.node == node && al.has_confirmed_tiles() && !al.has_stale_image())
                        || (!is_incomplete(node) && retained.iter().any(|rt| rt.key.node == node && rt.is_confirmed() && !rt.target.image_invalidated))
                };
                if !keep { recycle_coord_buf(pool, std::mem::take(coords)); }
                keep
            });
        }
        for al in active.iter() {
            if !al.complete || al.has_stale_image() {
                continue;
            }
            let confirmed_len = al
                .tiles
                .iter()
                .filter(|t| t.target.encode_sync.is_confirmed())
                .count();
            if confirmed_len == 0 {
                continue;
            }
            let entry = match out.entry(al.node) {
                Entry::Occupied(e) => {
                    let entry = e.into_mut();
                    if entry.3.is_empty() {
                        entry.0 = al.sig;
                        entry.1 = al.tile_size;
                        entry.2 = al.layer_size;
                    }
                    entry
                }
                Entry::Vacant(e) => {
                    let coords = take_coord_buf(pool, confirmed_len);
                    e.insert((al.sig, al.tile_size, al.layer_size, coords))
                }
            };
            entry.3.reserve(confirmed_len);
            for tile in &al.tiles {
                if tile.target.encode_sync.is_confirmed() {
                    entry.3.push(pack_tile_coord(tile.key.col, tile.key.row));
                }
            }
        }
        for rt in retained.iter() {
            if !rt.is_confirmed() || rt.target.image_invalidated || is_incomplete(rt.key.node) {
                continue;
            }
            match out.entry(rt.key.node) {
                Entry::Occupied(e) => {
                    let entry = e.into_mut();
                    if entry.3.is_empty() {
                        entry.0 = rt.key.sig;
                        entry.1 = rt.tile_size;
                        entry.2 = rt.layer_size;
                    }
                    if entry.0 == rt.key.sig && entry.1 == rt.tile_size && entry.2 == rt.layer_size {
                        entry.3.push(pack_tile_coord(rt.key.col, rt.key.row));
                    }
                }
                Entry::Vacant(e) => {
                    let mut coords = take_coord_buf(pool, 1);
                    coords.push(pack_tile_coord(rt.key.col, rt.key.row));
                    e.insert((rt.key.sig, rt.tile_size, rt.layer_size, coords));
                }
            }
        }
        for (_, _, _, coords) in out.values_mut() { sort_dedup_u64(coords); }
    }

    pub fn shrink_scratch(&mut self, plan_len: usize) {
        over_budget::shrink_tiled_scratch(self, plan_len);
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
    // Key off `rune_paint`'s own layout flag so Cargo unifying `rune-paint/test-hooks`
    // (for example via `rune-render-core/test-hooks`) while compiling `rune-render-fx` without
    // `test-hooks` does not trip the non-test 64-byte bound.
    if !rune_paint::TILE_GRID_HAS_TEST_FIELDS {
        assert!(std::mem::size_of::<TiledCandidate>() <= 64);
    }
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
    pub fn drop_monolithic_for_tiled(&mut self, accepted: &[TiledCandidate], spare_cap: u64, max_targets: usize) {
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
                self.park(evicted, spare_cap, max_targets);
            } else {
                idx += 1;
            }
        }
    }
}
