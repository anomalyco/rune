use rune_alloc::{SmallBuf, SmallVec};

use super::{
    BatchGroup, BatchStats, GapSummary, INLINE_BATCH_CAP, LayerStep, MAX_BATCH_MEMBERS, PackedTile,
    Plan, PrecomputedTile, PreparedInput, STEP, best_shelf_width_precomputed,
    materialize_shelf_pack_precomputed, single_batch_item,
};
use crate::{Instance, Kind};

pub(super) const GAP_INLINE_CAP: usize = 8;
const GAP_BUCKETS: usize = 8;
const EMPTY_GAP_BOX: [f32; 4] = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];

/// `backdrop_blur`-private wrapper around [`GapSummary`] storing inline exact write rects and
/// index-partitioned sub-union boxes so [`GapSummary`] keeps its original four-field layout.
#[derive(Clone, Copy)]
pub(super) struct IndexedGap {
    pub(super) summary: GapSummary,
    pub(super) inline_rects: [[f32; 4]; GAP_INLINE_CAP],
    pub(super) inline_len: u8,
    pub(super) inline_exact: bool,
    pub(super) buckets: [[f32; 4]; GAP_BUCKETS],
    /// First top-level instance index inside each bucket that wrote a rect (`u32::MAX` if empty),
    /// ensuring bucket rescans never enter the middle of a `Skip`/`Composite` layer span.
    pub(super) bucket_first: [u32; GAP_BUCKETS],
}

impl IndexedGap {
    #[inline]
    const fn barrier(start: u32, end: u32) -> Self {
        Self {
            summary: GapSummary { start, end, barrier: true, bounds: None },
            inline_rects: [[0.0; 4]; GAP_INLINE_CAP],
            inline_len: 0,
            inline_exact: true,
            buckets: [EMPTY_GAP_BOX; GAP_BUCKETS],
            bucket_first: [u32::MAX; GAP_BUCKETS],
        }
    }
}

pub use rune_paint::backdrop_math::rects_overlap;
#[cfg(test)]
pub(crate) use rune_paint::backdrop_math::{gap_touches_region, summarize_gap};

#[inline]
fn union_rect(cur: Option<[f32; 4]>, r: [f32; 4]) -> [f32; 4] {
    match cur {
        Some(c) => [c[0].min(r[0]), c[1].min(r[1]), c[2].max(r[2]), c[3].max(r[3])],
        None => r,
    }
}

#[inline]
fn rect_is_finite(r: [f32; 4]) -> bool {
    r[0].is_finite() && r[1].is_finite() && r[2].is_finite() && r[3].is_finite()
}

#[inline]
fn finish_batch_tiles(
    first_plan: Plan,
    cand_tiles: &[PrecomputedTile],
    cur_width: u32,
    cur_size: [u32; 2],
) -> SmallVec<PackedTile, INLINE_BATCH_CAP> {
    if cand_tiles.len() == 1 {
        debug_assert_eq!(first_plan.size, cur_size);
        return single_batch_item(PackedTile {
            origin: first_plan.origin,
            tile_origin: [0, 0],
            tile_size: first_plan.size,
        });
    }
    let packed = materialize_shelf_pack_precomputed(cand_tiles, cur_width);
    debug_assert_eq!(packed.total_size, cur_size);
    packed.tiles
}

enum WriteBounds {
    Empty,
    Rect([f32; 4]),
    Barrier,
}

/// Conservative device-pixel bounds written by a single non-`Layer` instance inside its pass.
fn instance_write_bounds(inst: &Instance) -> WriteBounds {
    match inst.kind() {
        Some(Kind::LayerEnd) => return WriteBounds::Empty,
        Some(Kind::Effect) => return WriteBounds::Barrier,
        _ => {}
    }
    let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
        return WriteBounds::Empty;
    };
    let c = inst.clip;
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()
        && c[0].is_finite() && c[1].is_finite() && c[2].is_finite() && c[3].is_finite())
    {
        return WriteBounds::Barrier;
    }
    // Pad by 1 px to cover rotated-glyph trig rounding and soft clip AA fringes.
    let pad = 1.0;
    let ix0 = (x0 - pad).max(c[0] - pad);
    let iy0 = (y0 - pad).max(c[1] - pad);
    let ix1 = (x1 + pad).min(c[2] + pad);
    let iy1 = (y1 + pad).min(c[3] + pad);
    if !(ix1 > ix0 && iy1 > iy0) {
        return WriteBounds::Empty;
    }
    WriteBounds::Rect([ix0, iy0, ix1, iy1])
}

fn summarize_gap_inner<const INDEXED: bool>(
    start: u32,
    end: u32,
    instances: &[Instance],
    surfaces: &[u32],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> IndexedGap {
    if surfaces.iter().any(|&before| before > start && before <= end) {
        return IndexedGap::barrier(start, end);
    }
    let gap_len = u64::from(end.saturating_sub(start));
    let mut bounds: Option<[f32; 4]> = None;
    let mut inline_rects = [[0.0; 4]; GAP_INLINE_CAP];
    let mut inline_len = 0u8;
    let mut inline_exact = INDEXED;
    let mut buckets = [EMPTY_GAP_BOX; GAP_BUCKETS];
    let mut bucket_first = [u32::MAX; GAP_BUCKETS];
    let mut record_write = |write_idx: u32, r: [f32; 4]| {
        bounds = Some(union_rect(bounds, r));
        if !INDEXED {
            return;
        }
        if inline_exact {
            if (inline_len as usize) < GAP_INLINE_CAP {
                inline_rects[inline_len as usize] = r;
                inline_len += 1;
            } else {
                inline_exact = false;
            }
        }
        if gap_len > GAP_INLINE_CAP as u64 {
            let b = ((u64::from(write_idx - start) * GAP_BUCKETS as u64) / gap_len) as usize;
            let cur = &mut buckets[b];
            if cur[0] > cur[2] {
                *cur = r;
                bucket_first[b] = write_idx;
            } else {
                *cur = [cur[0].min(r[0]), cur[1].min(r[1]), cur[2].max(r[2]), cur[3].max(r[3])];
            }
        }
    };
    let mut idx = start;
    while idx < end {
        let Some(inst) = instances.get(idx as usize) else {
            return IndexedGap::barrier(start, end);
        };
        if inst.kind() == Some(Kind::Layer) {
            match layer_at(idx) {
                Some(LayerStep::Skip { end: layer_end }) if layer_end >= idx => {
                    idx = layer_end.saturating_add(1);
                }
                Some(LayerStep::Inline) => idx += 1,
                Some(LayerStep::Composite { end: layer_end, bounds: lb }) if layer_end >= idx => {
                    if !rect_is_finite(lb) {
                        return IndexedGap::barrier(start, end);
                    }
                    if lb[2] > lb[0] && lb[3] > lb[1] {
                        record_write(idx, lb);
                    }
                    idx = layer_end.saturating_add(1);
                }
                _ => return IndexedGap::barrier(start, end),
            }
            continue;
        }
        match instance_write_bounds(inst) {
            WriteBounds::Empty => {}
            WriteBounds::Rect(r) => record_write(idx, r),
            WriteBounds::Barrier => return IndexedGap::barrier(start, end),
        }
        idx += 1;
    }
    IndexedGap {
        summary: GapSummary { start, end, barrier: false, bounds },
        inline_rects,
        inline_len,
        inline_exact,
        buckets,
        bucket_first,
    }
}

#[inline]
pub(super) fn summarize_indexed_gap(
    start: u32,
    end: u32,
    instances: &[Instance],
    surfaces: &[u32],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> IndexedGap {
    summarize_gap_inner::<true>(start, end, instances, surfaces, layer_at)
}

fn scan_gap_range(
    mut idx: u32,
    end: u32,
    region_px: [f32; 4],
    instances: &[Instance],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> bool {
    while idx < end {
        let Some(inst) = instances.get(idx as usize) else { return true; };
        if inst.kind() == Some(Kind::Layer) {
            match layer_at(idx) {
                Some(LayerStep::Skip { end: layer_end }) if layer_end >= idx => {
                    idx = layer_end.saturating_add(1);
                }
                Some(LayerStep::Inline) => idx += 1,
                Some(LayerStep::Composite { end: layer_end, bounds: lb }) if layer_end >= idx => {
                    if !rect_is_finite(lb) {
                        return true;
                    }
                    if lb[2] > lb[0] && lb[3] > lb[1] && rects_overlap(lb, region_px) {
                        return true;
                    }
                    idx = layer_end.saturating_add(1);
                }
                _ => return true,
            }
            continue;
        }
        match instance_write_bounds(inst) {
            WriteBounds::Empty => {}
            WriteBounds::Rect(r) if rects_overlap(r, region_px) => return true,
            WriteBounds::Rect(_) => {}
            WriteBounds::Barrier => return true,
        }
        idx += 1;
    }
    false
}

pub(super) fn indexed_gap_touches_region(
    gap: IndexedGap,
    region_px: [f32; 4],
    instances: &[Instance],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> bool {
    let summary = gap.summary;
    if summary.barrier { return true; }
    let Some(union) = summary.bounds else { return false; };
    if !rects_overlap(union, region_px) { return false; }
    if gap.inline_exact {
        return gap.inline_rects[..gap.inline_len as usize]
            .iter()
            .any(|&r| rects_overlap(r, region_px));
    }
    // Fast-reject box overlapped: prune against index-partitioned bucket union boxes before
    // scanning exact top-level draws to avoid diagonal false positives.
    let gap_len = u64::from(summary.end.saturating_sub(summary.start));
    for b in 0..GAP_BUCKETS {
        let box_b = gap.buckets[b];
        if box_b[0] > box_b[2] || box_b[1] > box_b[3] || !rects_overlap(box_b, region_px) {
            continue;
        }
        let b_hi = summary.start + (((b as u64 + 1) * gap_len).div_ceil(GAP_BUCKETS as u64)) as u32;
        if scan_gap_range(gap.bucket_first[b], b_hi, region_px, instances, layer_at) {
            return true;
        }
    }
    false
}

/// Candidate overlap-test region when `element_bounds_only` is enabled: the blurring element's
/// own clipped write bounds (including the conservative AA guard from [`instance_write_bounds`])
/// intersected with `region`, falling back to the full `region` (fail-closed) whenever the
/// instance is missing, empty, or produces a barrier or non-finite rect.
#[inline]
fn element_overlap_region(at: u32, region: [f32; 4], instances: &[Instance]) -> [f32; 4] {
    if !rect_is_finite(region) {
        return region;
    }
    match instances.get(at as usize).map(instance_write_bounds) {
        Some(WriteBounds::Rect(r)) => {
            let under = [
                region[0].max(r[0]),
                region[1].max(r[1]),
                region[2].min(r[2]),
                region[3].min(r[3]),
            ];
            if rect_is_finite(under) && under[2] > under[0] && under[3] > under[1] {
                under
            } else {
                region
            }
        }
        _ => region,
    }
}

/// Groups eligible `BackdropBlur` records by render pass (`target`) and merges consecutive
/// records into shared split batches whenever no intervening draw in that pass touches the
/// candidate's copied blur region and the packed tiles fit within `(max_dim, max_area)`.
pub fn plan_batches(
    inputs: &[PreparedInput],
    instances: &[Instance],
    surfaces: &[u32],
    allow_batching: bool,
    max_dim: u32,
    max_area: u64,
    layer_at: impl Fn(u32) -> Option<LayerStep>,
) -> Vec<BatchGroup> {
    plan_batches_with_bounds(
        inputs,
        instances,
        surfaces,
        allow_batching,
        max_dim,
        max_area,
        false,
        layer_at,
    )
}

/// Like [`plan_batches`], optionally testing intervening draws against only each candidate's own
/// clipped element bounds (`element_bounds_only = true`) instead of its full `3σ + 2` blur-reach
/// region. Directly overlapping glass, draws beneath the element, barriers, custom effects, native
/// surfaces, and non-finite bounds still split into separate batches.
#[allow(clippy::too_many_arguments)]
pub fn plan_batches_with_bounds(
    inputs: &[PreparedInput],
    instances: &[Instance],
    surfaces: &[u32],
    allow_batching: bool,
    max_dim: u32,
    max_area: u64,
    element_bounds_only: bool,
    layer_at: impl Fn(u32) -> Option<LayerStep>,
) -> Vec<BatchGroup> {
    if inputs.is_empty() { return Vec::new(); }
    if !allow_batching || inputs.len() == 1 {
        return inputs
            .iter()
            .enumerate()
            .map(|(idx, inp)| BatchGroup {
                members: single_batch_item(idx),
                tiles: single_batch_item(PackedTile {
                    origin: inp.plan.origin,
                    tile_origin: [0, 0],
                    tile_size: inp.plan.size,
                }),
                total_size: inp.plan.size,
            })
            .collect();
    }
    // Preserve ascending `at` order within each distinct target pass.
    let mut by_target: SmallBuf<(Option<usize>, SmallVec<usize, INLINE_BATCH_CAP>), 4> =
        SmallBuf::new();
    for (idx, inp) in inputs.iter().enumerate() {
        if let Some((_, list)) = by_target.iter_mut().find(|(t, _)| *t == inp.target) {
            list.push(idx);
        } else {
            by_target.push((inp.target, single_batch_item(idx)));
        }
    }
    // Seed the shared pyramid envelope with every record's unavoidable unpadded dimensions so
    // an earlier narrow batch prefers filling width already required by a later wide record.
    let mut frame_need = [STEP; 2];
    for inp in inputs {
        frame_need[0] = frame_need[0].max(inp.plan.size[0]);
        frame_need[1] = frame_need[1].max(inp.plan.size[1]);
    }
    let mut out = Vec::with_capacity(inputs.len());
    let mut cand_tiles = [PrecomputedTile::default(); MAX_BATCH_MEMBERS];
    // One gap scratch reused across every target pass instead of a fresh `Vec` per pass.
    let mut gaps: SmallBuf<IndexedGap, 8> = SmallBuf::new();
    for (_, mut list) in by_target {
        if list.len() == 1 {
            let idx = list[0];
            let p = inputs[idx].plan;
            // Move the pass's one-member list into the group rather than allocating a second buffer.
            out.push(BatchGroup {
                members: list,
                tiles: single_batch_item(PackedTile {
                    origin: p.origin,
                    tile_origin: [0, 0],
                    tile_size: p.size,
                }),
                total_size: p.size,
            });
            continue;
        }
        gaps.clear();
        gaps.extend(list.windows(2).map(|w| {
            summarize_indexed_gap(
                inputs[w[0]].at,
                inputs[w[1]].at,
                instances,
                surfaces,
                &layer_at,
            )
        }));
        let mut batch_start = 0usize;
        let mut first_plan = inputs[list[0]].plan;
        let mut cand_len = 1usize;
        let mut cur_width = first_plan.size[0];
        let mut cur_size = first_plan.size;
        let mut stats: Option<BatchStats> = None;
        let mut batch_gap_union: Option<[f32; 4]> = None;
        let mut batch_has_barrier = false;
        for pos in 1..list.len() {
            let can_extend = inputs[list[batch_start]].batchable
                && inputs[list[pos]].batchable
                && cand_len < MAX_BATCH_MEMBERS;
            let independent = if can_extend {
                if !batch_has_barrier {
                    let summary = gaps[pos - 1].summary;
                    if summary.barrier {
                        batch_has_barrier = true;
                    } else if let Some(bounds) = summary.bounds {
                        if rect_is_finite(bounds) {
                            batch_gap_union = Some(union_rect(batch_gap_union, bounds));
                        } else {
                            // Disable the AABB prune on non-finite bounds so `f32::{min,max}`
                            // can never drop a `NaN` or turn a gap probe into a false skip.
                            batch_has_barrier = true;
                        }
                    }
                }
                let r = inputs[list[pos]].plan.region;
                let r = if element_bounds_only {
                    element_overlap_region(inputs[list[pos]].at, r, instances)
                } else {
                    r
                };
                let region_px = [r[0].floor(), r[1].floor(), r[2].ceil(), r[3].ceil()];
                (!batch_has_barrier
                    && rect_is_finite(region_px)
                    && batch_gap_union.is_none_or(|u| !rects_overlap(u, region_px)))
                    || (batch_start..pos).all(|g| {
                        !indexed_gap_touches_region(gaps[g], region_px, instances, &layer_at)
                    })
            } else {
                false
            };
            let (computed_tile, next_pack) = if independent && max_dim >= STEP {
                let cur_stats = stats.unwrap_or_else(|| {
                    let first_tile = PrecomputedTile::from_leader(&first_plan);
                    cand_tiles[0] = first_tile;
                    BatchStats::from_first(first_tile)
                });
                let tile = PrecomputedTile::from_plan(&inputs[list[pos]].plan);
                cand_tiles[cand_len] = tile;
                let next_stats = cur_stats.push(tile);
                let pack = best_shelf_width_precomputed(
                    &cand_tiles[..=cand_len],
                    next_stats,
                    frame_need,
                    max_dim,
                    max_area,
                )
                .map(|(width, size)| (width, size, next_stats));
                (Some(tile), pack)
            } else {
                (None, None)
            };
            if let Some((width, size, next_stats)) = next_pack {
                cand_len += 1;
                stats = Some(next_stats);
                cur_width = width;
                cur_size = size;
            } else {
                let tiles =
                    finish_batch_tiles(first_plan, &cand_tiles[..cand_len], cur_width, cur_size);
                frame_need[0] = frame_need[0].max(cur_size[0]);
                frame_need[1] = frame_need[1].max(cur_size[1]);
                out.push(BatchGroup {
                    members: SmallVec::from(&list[batch_start..pos]),
                    tiles,
                    total_size: cur_size,
                });
                batch_start = pos;
                first_plan = inputs[list[pos]].plan;
                cand_len = 1;
                cur_width = first_plan.size[0];
                cur_size = first_plan.size;
                stats = computed_tile.map(|first_tile| {
                    cand_tiles[0] = first_tile;
                    BatchStats::from_first(first_tile)
                });
                batch_gap_union = None;
                batch_has_barrier = false;
            }
        }
        let tiles = finish_batch_tiles(first_plan, &cand_tiles[..cand_len], cur_width, cur_size);
        frame_need[0] = frame_need[0].max(cur_size[0]);
        frame_need[1] = frame_need[1].max(cur_size[1]);
        // Keep the final batch inline when a spilled pass shrinks within INLINE_BATCH_CAP;
        // otherwise shift its head out in place and move the existing list.
        let tail = list.len() - batch_start;
        let members = if list.spilled() && tail <= INLINE_BATCH_CAP {
            SmallVec::from(&list[batch_start..])
        } else {
            list.copy_within(batch_start.., 0);
            list.truncate(tail);
            list
        };
        out.push(BatchGroup {
            members,
            tiles,
            total_size: cur_size,
        });
    }
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| {
        inputs[a.members[0]].at < inputs[b.members[0]].at
    });
    out
}
