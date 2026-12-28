//! Pure planning, dependency analysis, and atlas shelf packing for `backdrop_blur`.
//!
//! Multiple independent `KIND_BACKDROP_BLUR` records in the same render pass share one
//! `ActivePass::split` and one packed pyramid texture (with one render pass per mip level across
//! the whole batch) whenever no draw between the batch leader and the candidate record can write
//! to the candidate's copied blur region (`rect` plus `3σ + 2` reach).

mod batches;

#[cfg(test)]
pub(crate) use self::batches::{gap_touches_region, summarize_gap};
pub use self::batches::{plan_batches, plan_batches_with_bounds, rects_overlap};
use rune_alloc::SmallVec;

use super::{MAX_BACKDROP_BLURS, SLOT, SLOTS, STEP};
use crate::Instance;
pub use rune_paint::backdrop_math::{
    GapSummary, LayerStep, Plan, level_scissor, levels, plan_region,
};

/// Maximum records packed into one shared pyramid batch. Bounds shelf-packing work to O(1) per
/// record while eliminating up to 96.9% of splits and pyramid passes on blur-heavy screens.
pub const MAX_BATCH_MEMBERS: usize = 32;

/// Inline element capacity for `PackedBatch::tiles` and `BatchGroup::{members, tiles}` before
/// spilling to the heap.
pub const INLINE_BATCH_CAP: usize = 8;

/// Returns the shrunk power-of-two uniform-slab slot capacity under 4× hysteresis, or `capacity`
/// when `needed` is zero, above `capacity / 4`, or `capacity` is already at or below `initial_cap`.
#[inline]
pub(crate) const fn shrink_uniform_slab_capacity(
    needed: usize,
    capacity: usize,
    initial_cap: usize,
) -> usize {
    if needed > 0 && needed <= capacity / 4 && capacity > initial_cap {
        let doubled = match needed.checked_mul(2) {
            Some(v) => v,
            None => return capacity,
        };
        let pow2 = match doubled.checked_next_power_of_two() {
            Some(v) => v,
            None => return capacity,
        };
        let target = if pow2 > initial_cap { pow2 } else { initial_cap };
        if target < capacity { target } else { capacity }
    } else {
        capacity
    }
}

/// Computes the shrunk slot capacity when `needed <= capacity` and a deferred idle shrink is
/// pending: resets to `initial_cap` when `needed == 0`, otherwise rounds `needed` up to a power
/// of two at least `initial_cap`, never exceeding `capacity`.
#[inline]
pub(crate) const fn pending_uniform_slab_capacity(
    needed: usize,
    capacity: usize,
    initial_cap: usize,
) -> usize {
    let raw = if needed == 0 {
        initial_cap
    } else {
        match needed.checked_next_power_of_two() {
            Some(pow2) => if pow2 > initial_cap { pow2 } else { initial_cap },
            None => capacity,
        }
    };
    if raw < capacity { raw } else { capacity }
}

/// Computes the next uniform-slot capacity for `count` blur records without exceeding
/// `max_buffer_size` or the `u32` dynamic-offset range, shrinking under 4× hysteresis once a
/// transient burst recedes.
pub fn target_capacity(current: usize, count: usize, max_buffer_size: u64) -> usize {
    if count <= current {
        return shrink_uniform_slab_capacity(count, current, MAX_BACKDROP_BLURS);
    }
    let stride = SLOTS as u64 * SLOT;
    let max_cap = (max_buffer_size.min(u32::MAX as u64) / stride) as usize;
    count
        .checked_next_power_of_two()
        .unwrap_or(usize::MAX)
        .max(MAX_BACKDROP_BLURS)
        .min(max_cap)
        .max(current)
}

/// Picks the level-0 pyramid dimensions (in half-resolution texels, multiples of `STEP`) for a
/// frame needing `need` inside window cap `cap`. Keeps `have` (growing axes as needed up to `cap`)
/// while its area is at most four times `need`'s area, and shrinks directly to `need` once a large
/// transient blur (such as a full-window dropzone) closes and leaves only a small control.
pub fn pyramid_target_size(have: Option<[u32; 2]>, need: [u32; 2], cap: [u32; 2]) -> [u32; 2] {
    let need = [need[0].max(STEP), need[1].max(STEP)];
    let area = |s: [u32; 2]| u64::from(s[0]) * u64::from(s[1]);
    let limit = area(need).saturating_mul(4);
    match have {
        Some(h) if area(h) <= limit => {
            let grown = [0, 1].map(|k| h[k].min(cap[k]).max(need[k]));
            if area(grown) <= limit { grown } else { need }
        }
        _ => need,
    }
}

/// Returns the hysteresis dimension cap passed to `pyramid_target_size`: keeps pooled packed
/// pyramids up to `max_dim` (subject to the 4× area shrink rule) so small batch-size oscillations
/// such as 17 ↔ 16 visible pills do not reallocate both 7-mip chains every frame.
pub fn pyramid_cap(need: [u32; 2], max_dim: u32) -> [u32; 2] {
    [max_dim.max(need[0]), max_dim.max(need[1])]
}

/// Computes the per-batch packed pyramid dimension cap (`STEP`-aligned) and level-0 texel area
/// ceiling for a `(vw, vh)` viewport and adapter `max_texture_dimension_2d`.
pub fn pack_area_limit(vw: u32, vh: u32, max_texture_dim: u32) -> (u32, u64) {
    let aligned_max = (max_texture_dim / STEP) * STEP;
    let base_cap = [vw, vh].map(|v| (v.div_ceil(2) + STEP).next_multiple_of(STEP));
    let window_area = u64::from(base_cap[0]).saturating_mul(u64::from(base_cap[1]));
    let floor_area = u64::from(STEP) * u64::from(STEP) * 16;
    let dim_area = u64::from(aligned_max).saturating_mul(u64::from(aligned_max));
    (aligned_max, window_area.saturating_mul(2).max(floor_area).min(dim_area))
}

/// Scissor `(x, y, width, height)` in pyramid level `m` for a record placed at `tile_origin`
/// with tile dimensions `tile_size`. Singleton batches (`!batched`) clamp against the full
/// `pyramid_size`, preserving unbatched edge behavior verbatim; packed batches clamp strictly
/// inside their own `STEP`-aligned tile so sibling draws remain pairwise disjoint at every mip.
pub fn tile_level_scissor(
    region: [f32; 4],
    origin: [f32; 2],
    tile_origin: [u32; 2],
    tile_size: [u32; 2],
    pyramid_size: [u32; 2],
    batched: bool,
    m: usize,
) -> (u32, u32, u32, u32) {
    if !batched {
        let (x, y, r, b) = level_scissor(region, origin, pyramid_size, m);
        return (x, y, r - x, b - y);
    }
    let (lx, ly, lr, lb) = level_scissor(region, origin, tile_size, m);
    let (gx, gy) = (tile_origin[0] >> m, tile_origin[1] >> m);
    (gx + lx, gy + ly, lr - lx, lb - ly)
}

/// Returns `true` when an isolated-layer `BackdropBlur` record's composite scissor stays within
/// `[0, vw] × [0, vh]`. Inside isolated rotated, blurred, or cached layers (`target.is_some()`),
/// fragments outside the viewport sample past `plan_region`'s viewport-clamped `align` guard
/// because `backdrop_composite.wgsl` does not clamp to `u.region`; keeping such records in
/// singleton batches (`tile_origin == [0, 0]`) avoids cross-tile bleed without modifying WGSL.
pub fn composite_within_viewport(
    inst: &Instance,
    layer_origin: [f32; 2],
    layer_size: [u32; 2],
    viewport: (u32, u32),
) -> bool {
    let (r, c) = (inst.rect, inst.clip);
    if !r.iter().all(|v| v.is_finite())
        || !c.iter().all(|v| v.is_finite())
        || !layer_origin.iter().all(|v| v.is_finite())
    {
        return false;
    }
    let edge = |v: f32, o: f32, max: u32| (v - o).clamp(0.0, max as f32) as u32;
    let (x0, y0) = (
        edge(r[0].max(c[0]).floor(), layer_origin[0], layer_size[0]),
        edge(r[1].max(c[1]).floor(), layer_origin[1], layer_size[1]),
    );
    let (x1, y1) = (
        edge((r[0] + r[2]).min(c[2]).ceil(), layer_origin[0], layer_size[0]),
        edge((r[1] + r[3]).min(c[3]).ceil(), layer_origin[1], layer_size[1]),
    );
    if x1 <= x0 || y1 <= y0 { return true; }
    let (sx0, sy0) = (layer_origin[0] + x0 as f32, layer_origin[1] + y0 as f32);
    let (sx1, sy1) = (layer_origin[0] + x1 as f32, layer_origin[1] + y1 as f32);
    sx0 >= 0.0 && sy0 >= 0.0 && sx1 <= viewport.0 as f32 && sy1 <= viewport.1 as f32
}

/// One eligible `KIND_BACKDROP_BLUR` record entering batch planning.
#[derive(Clone, Copy, Debug)]
pub struct PreparedInput {
    pub at: u32,
    /// `None` for the root frame pass, `Some(layer_idx)` for an isolated layer pass.
    pub target: Option<usize>,
    /// `false` when the record must stay in its own singleton batch (e.g. an isolated-layer
    /// composite extending outside the viewport).
    pub batchable: bool,
    pub plan: Plan,
}

/// One record's placement inside its batch's packed pyramid atlas (level-0 half-res texels).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PackedTile {
    /// Window device-pixel origin aligned to `2 << levels`. Shifted left/up by `align` when
    /// `tile_origin` sits past `0` so bilinear taps at every mip stay strictly inside this tile.
    pub origin: [f32; 2],
    /// Level-0 offset inside the shared pyramid texture (multiples of `STEP`).
    pub tile_origin: [u32; 2],
    /// Level-0 dimensions of this tile (positive multiples of `STEP`).
    pub tile_size: [u32; 2],
}

/// Packed layout for a batch of one or more blur records.
#[derive(Clone, Debug, PartialEq)]
pub struct PackedBatch {
    pub tiles: SmallVec<PackedTile, INLINE_BATCH_CAP>,
    pub total_size: [u32; 2],
}

/// A planned group of independent blur records drawn in the same pass that share one split.
#[derive(Clone, Debug)]
pub struct BatchGroup {
    /// Indices into the caller's `inputs` slice, in ascending `at` order.
    pub members: SmallVec<usize, INLINE_BATCH_CAP>,
    /// Tile placement parallel to `members`.
    pub tiles: SmallVec<PackedTile, INLINE_BATCH_CAP>,
    /// Minimum level-0 pyramid dimensions required by this batch (multiples of `STEP`).
    pub total_size: [u32; 2],
}

#[inline]
pub(super) fn single_batch_item<T: Default + Copy>(value: T) -> SmallVec<T, INLINE_BATCH_CAP> {
    let mut out = SmallVec::new();
    out.push(value);
    out
}

/// Computes the shifted origin and padded `STEP`-aligned level-0 tile size for a record inside a
/// multi-record batch. Adding one level-`n` texel (`align = 2 << levels` window pixels) on every
/// interior side guarantees that `level_scissor` renders edge-clamped guard texels inside the tile
/// at every mip level `0..=levels`, so bilinear taps never read neighbouring tiles or cleared
/// hysteresis slack (preserving viewport-edge repeat without darkening).
fn padded_tile(plan: &Plan, pad_left: bool, pad_top: bool) -> ([f32; 2], [u32; 2]) {
    let align = (2u32 << plan.levels) as f32;
    let origin = [
        if pad_left { plan.origin[0] - align } else { plan.origin[0] },
        if pad_top { plan.origin[1] - align } else { plan.origin[1] },
    ];
    let size = [0, 1].map(|k| {
        let span_px = plan.region[k + 2] - origin[k] + align;
        let texels = (span_px / 2.0).ceil() as u32;
        texels.next_multiple_of(STEP).max(STEP)
    });
    (origin, size)
}

/// Precomputed axis-independent tile geometry for one candidate inside a multi-record batch.
///
/// Because [`padded_tile`] evaluates X and Y independently, computing `(false, false)` and
/// `(true, true)` once covers all four `(pad_left, pad_top)` placements without repeating
/// `f32::ceil` during shelf simulation.
#[derive(Clone, Copy, Default)]
pub(super) struct PrecomputedTile {
    pub(super) unpad_origin: [f32; 2],
    pub(super) pad_origin: [f32; 2],
    pub(super) w: [u32; 2],
    pub(super) h: [u32; 2],
}

impl PrecomputedTile {
    /// Precomputes a batch leader (`idx == 0`), always placed at `(0, 0)` without left/top padding.
    #[inline]
    pub(super) fn from_leader(plan: &Plan) -> Self {
        let (unpad_origin, [unpad_w, unpad_h]) = padded_tile(plan, false, false);
        Self {
            unpad_origin,
            pad_origin: unpad_origin,
            w: [unpad_w, unpad_w],
            h: [unpad_h, unpad_h],
        }
    }

    #[inline]
    pub(super) fn from_plan(plan: &Plan) -> Self {
        let (unpad_origin, [unpad_w, unpad_h]) = padded_tile(plan, false, false);
        let (pad_origin, [pad_w, pad_h]) = padded_tile(plan, true, true);
        Self { unpad_origin, pad_origin, w: [unpad_w, pad_w], h: [unpad_h, pad_h] }
    }
}

/// Incremental candidate-width statistics for [`best_shelf_width_precomputed`] in O(1) per tile.
#[derive(Clone, Copy)]
pub(super) struct BatchStats {
    max_w: u32,
    sum_w: u32,
    sum_area: u64,
}

impl BatchStats {
    #[inline]
    pub(super) fn from_first(tile: PrecomputedTile) -> Self {
        Self {
            max_w: STEP.max(tile.w[0]),
            sum_w: tile.w[0],
            sum_area: u64::from(tile.w[0]) * u64::from(tile.h[0]),
        }
    }

    #[inline]
    pub(super) fn push(self, tile: PrecomputedTile) -> Self {
        // Multi-member `s_left` uses padded X and unpadded Y (`padded_tile(p, true, false)`).
        let w_left = tile.w[1];
        Self {
            max_w: self.max_w.max(tile.w[0]),
            sum_w: self.sum_w.saturating_add(w_left),
            sum_area: self.sum_area.saturating_add(u64::from(w_left) * u64::from(tile.h[0])),
        }
    }
}

fn shelf_measure_precomputed(
    tiles: &[PrecomputedTile],
    target_w: u32,
    frame_need: [u32; 2],
    max_dim: u32,
    max_area: u64,
) -> Option<[u32; 2]> {
    let (mut cx, mut sy, mut sh, mut used_w) = (0u32, 0u32, 0u32, 0u32);
    for tile in tiles {
        let mut w = tile.w[usize::from(cx > 0)];
        if cx > 0 && cx.saturating_add(w) > target_w {
            sy = sy.checked_add(sh)?;
            cx = 0;
            sh = 0;
            w = tile.w[0];
        }
        let h = tile.h[usize::from(sy > 0)];
        let nx = cx.checked_add(w)?;
        let ny = sy.checked_add(h)?;
        if nx > max_dim || ny > max_dim { return None; }
        cx = nx;
        used_w = used_w.max(cx);
        sh = sh.max(h);
    }
    let total_h = sy.checked_add(sh)?;
    let combined_w = used_w.max(frame_need[0]);
    let combined_h = total_h.max(frame_need[1]);
    if total_h > max_dim || u64::from(combined_w).saturating_mul(u64::from(combined_h)) > max_area {
        return None;
    }
    Some([used_w, total_h])
}

pub(super) fn best_shelf_width_precomputed(
    tiles: &[PrecomputedTile],
    stats: BatchStats,
    frame_need: [u32; 2],
    max_dim: u32,
    max_area: u64,
) -> Option<(u32, [u32; 2])> {
    debug_assert!(tiles.len() >= 2);
    let aligned_max = (max_dim / STEP) * STEP;
    if aligned_max < STEP || stats.max_w > aligned_max { return None; }
    let raw_sqrt = ((stats.sum_area as f64).sqrt().ceil() as u32).min(aligned_max);
    let sqrt_w = raw_sqrt.next_multiple_of(STEP).clamp(stats.max_w, aligned_max);
    let frame_w = frame_need[0].clamp(stats.max_w, aligned_max);
    let candidates = [stats.max_w, stats.sum_w.min(aligned_max), sqrt_w, frame_w];
    let mut best: Option<(u32, [u32; 2])> = None;
    for (ci, &tw) in candidates.iter().enumerate() {
        if candidates[..ci].contains(&tw) { continue; }
        let Some(total) =
            shelf_measure_precomputed(tiles, tw, frame_need, aligned_max, max_area)
        else {
            continue;
        };
        if best.is_none_or(|(_, b)| is_better_pack(total, b, frame_need)) {
            best = Some((tw, total));
        }
    }
    best
}

pub(super) fn materialize_shelf_pack_precomputed(
    tiles: &[PrecomputedTile],
    target_w: u32,
) -> PackedBatch {
    debug_assert!(tiles.len() >= 2);
    let mut out = SmallVec::with_capacity(tiles.len());
    let (mut cx, mut sy, mut sh, mut used_w) = (0u32, 0u32, 0u32, 0u32);
    for tile in tiles {
        let mut w = tile.w[usize::from(cx > 0)];
        if cx > 0 && cx.saturating_add(w) > target_w {
            sy += sh;
            cx = 0;
            sh = 0;
            w = tile.w[0];
        }
        let pad_left = cx > 0;
        let pad_top = sy > 0;
        let h = tile.h[usize::from(pad_top)];
        let origin = [
            if pad_left { tile.pad_origin[0] } else { tile.unpad_origin[0] },
            if pad_top { tile.pad_origin[1] } else { tile.unpad_origin[1] },
        ];
        out.push(PackedTile { origin, tile_origin: [cx, sy], tile_size: [w, h] });
        cx += w;
        used_w = used_w.max(cx);
        sh = sh.max(h);
    }
    PackedBatch { tiles: out, total_size: [used_w, sy + sh] }
}

/// Packs `plans` into disjoint `STEP`-aligned level-0 pyramid tiles within `(max_dim, max_area)`,
/// accounting for the shared frame pyramid's existing `frame_need` per-axis envelope so mixed
/// aspect-ratio batches do not balloon `max_w * max_h`. A singleton batch keeps its exact
/// unpadded `Plan` geometry with zero guard expansion.
pub fn pack_batch(
    plans: &[Plan],
    frame_need: [u32; 2],
    max_dim: u32,
    max_area: u64,
) -> Option<PackedBatch> {
    let (&first, rest) = plans.split_first()?;
    if rest.is_empty() {
        return Some(PackedBatch {
            tiles: single_batch_item(PackedTile {
                origin: first.origin,
                tile_origin: [0, 0],
                tile_size: first.size,
            }),
            total_size: first.size,
        });
    }
    if max_dim < STEP { return None; }
    let mut tiles: SmallVec<PrecomputedTile, MAX_BATCH_MEMBERS> =
        SmallVec::with_capacity(plans.len());
    let first_tile = PrecomputedTile::from_leader(&first);
    tiles.push(first_tile);
    let mut stats = BatchStats::from_first(first_tile);
    for plan in rest {
        let tile = PrecomputedTile::from_plan(plan);
        tiles.push(tile);
        stats = stats.push(tile);
    }
    let (target_w, total_size) =
        best_shelf_width_precomputed(&tiles, stats, frame_need, max_dim, max_area)?;
    let packed = materialize_shelf_pack_precomputed(&tiles, target_w);
    debug_assert_eq!(packed.total_size, total_size);
    Some(packed)
}

fn is_better_pack(cand: [u32; 2], best: [u32; 2], frame_need: [u32; 2]) -> bool {
    let metrics = |[w, h]: [u32; 2]| {
        let cw = w.max(frame_need[0]);
        let ch = h.max(frame_need[1]);
        let combined = u64::from(cw).saturating_mul(u64::from(ch));
        let area = u64::from(w).saturating_mul(u64::from(h));
        let compact = cw <= ch.saturating_mul(4) && ch <= cw.saturating_mul(4);
        (combined, area, w.max(h), compact)
    };
    let (cc, ca, cm, c_ok) = metrics(cand);
    let (bc, ba, bm, b_ok) = metrics(best);
    // Prefer a compact (<= 4:1) layout over an extreme 1D strip when within 25% combined area,
    // avoiding prime-count orientation flips (e.g. 16 square <-> 17 vertical strip).
    if c_ok != b_ok {
        if c_ok && cc.saturating_mul(4) <= bc.saturating_mul(5) { return true; }
        if b_ok && bc.saturating_mul(4) <= cc.saturating_mul(5) { return false; }
    }
    (cc, ca, cm) < (bc, ba, bm)
}

/// Exact geometry and batch-tile signature of one record encoded into `Pyramid::up[0]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachedRecord {
    pub at: u32,
    pub levels: u8,
    pub batched: bool,
    pub share_bits: u32,
    pub region_bits: [u32; 4],
    pub origin_bits: [u32; 2],
    pub tile_origin: [u32; 2],
    pub tile_size: [u32; 2],
}

/// Number of pyramid render passes (`down` + `up`) required for a batch whose deepest member
/// uses `max_levels` (`levels + 1` down passes and `levels` up passes).
#[cfg(any(test, feature = "test-hooks"))]
pub fn batch_pyramid_passes(max_levels: usize) -> usize {
    max_levels * 2 + 1
}

impl super::BackdropBlur {
    /// Estimated retained Rust-heap capacity of CPU-side vectors on this `BackdropBlur`.
    pub fn cpu_heap_bytes(&self) -> usize {
        let filter_bytes = self.filter.as_ref().map_or(0, super::filter::BackdropFilterGpu::cpu_heap_bytes);
        self.warmed.composites.capacity()
            * std::mem::size_of::<(rune_gpu::TextureFormat, crate::pipelines::cache::BackdropCompositePipelines)>()
            + self.first.capacity() * std::mem::size_of::<(rune_gpu::TextureFormat, rune_gpu::BindGroup)>()
            + self.records.capacity() * std::mem::size_of::<super::Record>()
            + self.batches.capacity() * std::mem::size_of::<super::Batch>()
            + self.batch_members.capacity() * std::mem::size_of::<u32>()
            + self.batch_regions.capacity() * std::mem::size_of::<[f32; 4]>()
            + self.inputs.capacity() * std::mem::size_of::<PreparedInput>()
            + self.surface_positions.capacity() * std::mem::size_of::<u32>()
            + self.levels.capacity()
            + filter_bytes
    }

    /// Syncs the `rune.render.backdrop_blur_cpu` heap lease when `procwatch::gauges_enabled()`.
    pub fn sync_cpu_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.cpu_heap_bytes();
            self.cpu_gauge.set(bytes);
        }
    }

    /// Returns `(pyramid_bytes, pyramid_allocs, persistent_bytes, persistent_used_bytes, persistent_allocs)`.
    pub fn residency_bytes(&self) -> (u64, u32, u64, u64, u32) {
        let (pyr_bytes, pyr_allocs, stand_ins, uniforms, filter_allocs) = self.gpu_parts();
        let filter_used = (self.records.iter().filter(|r| r.filter_slot.is_some()).count() as u64).saturating_mul(SLOT);
        let uniforms_used = ((self.records.len().saturating_mul(SLOTS)) as u64).saturating_mul(SLOT).saturating_add(filter_used).min(uniforms);
        (pyr_bytes, pyr_allocs, uniforms.saturating_add(stand_ins), uniforms_used.saturating_add(stand_ins), 3 + filter_allocs)
    }

    /// Returns `(texture_bytes, texture_count, uniform_buffer_bytes, uniform_buffer_count)`.
    pub fn gpu_resource_bytes(&self) -> (u64, u32, u64, u32) {
        let (pyr_bytes, pyr_allocs, stand_ins, uniforms, filter_allocs) = self.gpu_parts();
        (pyr_bytes.saturating_add(stand_ins), pyr_allocs.saturating_add(2), uniforms, 1 + filter_allocs)
    }

    fn gpu_parts(&self) -> (u64, u32, u64, u64, u32) {
        let bpp = u64::from(self.warmed.format.block_copy_size(None).unwrap_or(4));
        let (pyr_bytes, pyr_allocs) = self.pyramid.as_ref().map_or((0, 0), |p| {
            let down = crate::residency::mip_chain_bytes(p.size[0], p.size[1], p.down.len() as u32, 1, bpp);
            let up = crate::residency::mip_chain_bytes(p.size[0], p.size[1], p.up.len() as u32, 1, bpp);
            (down.saturating_add(up), 2)
        });
        let (filter_bytes, filter_allocs) = self.filter.as_ref().map_or((0, 0), |f| (f.uniforms.size(), 1));
        (pyr_bytes, pyr_allocs, crate::residency::texture_logical_bytes(&self.white).saturating_add(bpp), self.uniforms.size().saturating_add(filter_bytes), filter_allocs)
    }
}

#[cold]
#[inline(never)]
pub(super) fn log_encode_batch_fallback(
    reason: &'static str,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    first: &[(rune_gpu::TextureFormat, rune_gpu::BindGroup)],
    members: usize,
) {
    crate::gpu_log_fallback_once(("backdrop_blur::encode_batch", reason, format, in_layer), || {
        let bound: Vec<rune_gpu::TextureFormat> = first.iter().map(|(f, _)| *f).collect();
        format!(
            "rune: backdrop_blur encode_batch skipped ({reason}: format={format:?}, in_layer={in_layer}, members={members}, bound_formats={bound:?})"
        )
    });
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
