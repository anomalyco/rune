use super::{
    BatchGroup, GapSummary, LayerStep, MAX_BATCH_MEMBERS, PackedBatch, PackedTile, Plan, PreparedInput, STEP,
    pack_batch,
};
use crate::{Instance, Kind};

/// NaN-safe half-open axis-aligned rectangle overlap test: returns `true` when any coordinate is
/// non-finite so degenerate records conservatively stay unbatched.
#[inline]
pub fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    !(a[2] <= b[0] || a[0] >= b[2] || a[3] <= b[1] || a[1] >= b[3])
}

#[inline]
fn union_rect(cur: Option<[f32; 4]>, r: [f32; 4]) -> [f32; 4] {
    match cur {
        Some(c) => [c[0].min(r[0]), c[1].min(r[1]), c[2].max(r[2]), c[3].max(r[3])],
        None => r,
    }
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

pub(crate) fn summarize_gap(
    start: u32,
    end: u32,
    instances: &[Instance],
    surfaces: &[u32],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> GapSummary {
    if surfaces.iter().any(|&before| before > start && before <= end) {
        return GapSummary { start, end, barrier: true, bounds: None };
    }
    let mut bounds: Option<[f32; 4]> = None;
    let mut idx = start;
    while idx < end {
        let Some(inst) = instances.get(idx as usize) else {
            return GapSummary { start, end, barrier: true, bounds: None };
        };
        if inst.kind() == Some(Kind::Layer) {
            match layer_at(idx) {
                Some(LayerStep::Skip { end: layer_end }) if layer_end >= idx => {
                    idx = layer_end.saturating_add(1);
                }
                Some(LayerStep::Inline) => idx += 1,
                Some(LayerStep::Composite { end: layer_end, bounds: lb }) if layer_end >= idx => {
                    if lb[2] > lb[0] && lb[3] > lb[1] {
                        bounds = Some(union_rect(bounds, lb));
                    }
                    idx = layer_end.saturating_add(1);
                }
                _ => return GapSummary { start, end, barrier: true, bounds: None },
            }
            continue;
        }
        match instance_write_bounds(inst) {
            WriteBounds::Empty => {}
            WriteBounds::Rect(r) => bounds = Some(union_rect(bounds, r)),
            WriteBounds::Barrier => return GapSummary { start, end, barrier: true, bounds: None },
        }
        idx += 1;
    }
    GapSummary { start, end, barrier: false, bounds }
}

pub(crate) fn gap_touches_region(
    gap: GapSummary,
    region_px: [f32; 4],
    instances: &[Instance],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> bool {
    if gap.barrier { return true; }
    let Some(union) = gap.bounds else { return false; };
    if !rects_overlap(union, region_px) { return false; }
    // Fast-reject box overlapped: check exact individual draws to avoid diagonal false positives.
    let mut idx = gap.start;
    while idx < gap.end {
        let Some(inst) = instances.get(idx as usize) else { return true; };
        if inst.kind() == Some(Kind::Layer) {
            match layer_at(idx) {
                Some(LayerStep::Skip { end: layer_end }) if layer_end >= idx => {
                    idx = layer_end.saturating_add(1);
                }
                Some(LayerStep::Inline) => idx += 1,
                Some(LayerStep::Composite { end: layer_end, bounds: lb }) if layer_end >= idx => {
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
    if inputs.is_empty() { return Vec::new(); }
    if !allow_batching || inputs.len() == 1 {
        return inputs
            .iter()
            .enumerate()
            .map(|(idx, inp)| BatchGroup {
                members: vec![idx],
                tiles: vec![PackedTile {
                    origin: inp.plan.origin,
                    tile_origin: [0, 0],
                    tile_size: inp.plan.size,
                }],
                total_size: inp.plan.size,
            })
            .collect();
    }
    // Preserve ascending `at` order within each distinct target pass.
    let mut by_target: Vec<(Option<usize>, Vec<usize>)> = Vec::with_capacity(inputs.len().min(4));
    for (idx, inp) in inputs.iter().enumerate() {
        if let Some((_, list)) = by_target.iter_mut().find(|(t, _)| *t == inp.target) {
            list.push(idx);
        } else {
            by_target.push((inp.target, vec![idx]));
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
    let mut cand_plans: Vec<Plan> = Vec::with_capacity(inputs.len());
    // One gap scratch reused across every target pass instead of a fresh `Vec` per pass.
    let mut gaps: Vec<GapSummary> = Vec::new();
    for (_, mut list) in by_target {
        if list.len() == 1 {
            let idx = list[0];
            let p = inputs[idx].plan;
            // Move the pass's one-member list into the group rather than allocating `vec![idx]`.
            out.push(BatchGroup {
                members: list,
                tiles: vec![PackedTile { origin: p.origin, tile_origin: [0, 0], tile_size: p.size }],
                total_size: p.size,
            });
            continue;
        }
        gaps.clear();
        gaps.extend(list.windows(2).map(|w| {
            summarize_gap(
                inputs[w[0]].at,
                inputs[w[1]].at,
                instances,
                surfaces,
                &layer_at,
            )
        }));
        let mut batch_start = 0usize;
        let first_plan = inputs[list[0]].plan;
        let mut cur_pack = PackedBatch {
            tiles: vec![PackedTile {
                origin: first_plan.origin,
                tile_origin: [0, 0],
                tile_size: first_plan.size,
            }],
            total_size: first_plan.size,
        };
        for pos in 1..list.len() {
            let r = inputs[list[pos]].plan.region;
            let region_px = [r[0].floor(), r[1].floor(), r[2].ceil(), r[3].ceil()];
            let independent = inputs[list[batch_start]].batchable
                && inputs[list[pos]].batchable
                && (pos - batch_start) < MAX_BATCH_MEMBERS
                && (batch_start..pos).all(|g| !gap_touches_region(gaps[g], region_px, instances, &layer_at));
            let next_pack = if independent {
                cand_plans.clear();
                cand_plans.extend(list[batch_start..=pos].iter().map(|&i| inputs[i].plan));
                pack_batch(&cand_plans, frame_need, max_dim, max_area)
            } else {
                None
            };
            if let Some(packed) = next_pack {
                cur_pack = packed;
            } else {
                frame_need[0] = frame_need[0].max(cur_pack.total_size[0]);
                frame_need[1] = frame_need[1].max(cur_pack.total_size[1]);
                out.push(BatchGroup {
                    members: list[batch_start..pos].to_vec(),
                    tiles: cur_pack.tiles,
                    total_size: cur_pack.total_size,
                });
                batch_start = pos;
                let p = inputs[list[pos]].plan;
                cur_pack = PackedBatch {
                    tiles: vec![PackedTile { origin: p.origin, tile_origin: [0, 0], tile_size: p.size }],
                    total_size: p.size,
                };
            }
        }
        frame_need[0] = frame_need[0].max(cur_pack.total_size[0]);
        frame_need[1] = frame_need[1].max(cur_pack.total_size[1]);
        // The final batch takes the pass's own list (its head shifted out in place), not a copy.
        let tail = list.len() - batch_start;
        list.copy_within(batch_start.., 0);
        list.truncate(tail);
        out.push(BatchGroup {
            members: list,
            tiles: cur_pack.tiles,
            total_size: cur_pack.total_size,
        });
    }
    out.sort_unstable_by_key(|g| inputs[g.members[0]].at);
    out
}
