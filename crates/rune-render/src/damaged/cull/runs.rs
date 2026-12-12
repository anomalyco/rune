//! Partial-frame run culling: for each damage rectangle, the ascending unit ranges that reach it
//! (a pixel wider still), bridging short gaps of plain instances into one draw.

use super::bounds::is_plain_inline_layer;
use super::{
    Cull, Instance, Kind, MAX_RECTS, Runs, UNIT_BLOCK, UnitBlock, Units, hash_block_geom,
    hash_block_layers, layer_scope_bounds, rect_empty, rect_to_u32, unit_bounds,
};
use crate::NO_CLIP;

const GAP_BRIDGE_MAX: u32 = 16;

const _: () = assert!(MAX_RECTS <= 64);

/// Whether non-empty bounds `b` intersect `r` expanded by 1 device pixel (`b[0] - 1 < r[2]`, etc.),
/// expressed with `<=` so extreme `i32` coordinates never overflow and each test avoids four adds.
#[inline(always)]
pub fn rect_reaches(b: &[i32; 4], r: &[i32; 4]) -> bool {
    b[0] <= r[2] && r[0] <= b[2] && b[1] <= r[3] && r[1] <= b[3]
}

#[inline(always)]
fn kind_is_gap_barrier(kind: Option<Kind>) -> bool {
    matches!(kind, Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect))
}

#[inline(always)]
fn rect_intersect(a: &[i32; 4], b: &[i32; 4]) -> [i32; 4] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

#[inline]
fn inline_clip_i32(clip: [f32; 4]) -> [i32; 4] {
    if clip == NO_CLIP {
        [i32::MIN, i32::MIN, i32::MAX, i32::MAX]
    } else {
        const LIM: f32 = 1_073_741_824.0;
        [
            clip[0].floor().clamp(-LIM, LIM) as i32,
            clip[1].floor().clamp(-LIM, LIM) as i32,
            clip[2].ceil().clamp(-LIM, LIM) as i32,
            clip[3].ceil().clamp(-LIM, LIM) as i32,
        ]
    }
}

/// Updates the enclosing plain-inline clip stack when `unit` is a single-instance `Kind::Layer`
/// or `Kind::LayerEnd` marker. Returns `true` when `unit` was a plain-inline marker (which must
/// act as a gap barrier and never be emitted as an unmatched run).
#[inline]
fn step_inline_marker(
    instances: &[Instance],
    unit: &std::ops::Range<u32>,
    b: &[i32; 4],
    inline_clips: &mut Vec<[i32; 4]>,
) -> bool {
    if !rect_empty(b) || unit.end - unit.start != 1 {
        return false;
    }
    let inst = &instances[unit.start as usize];
    match inst.kind() {
        Some(Kind::Layer) => {
            let clip = inline_clip_i32(inst.clip);
            let eff = match inline_clips.last() {
                Some(outer) => rect_intersect(outer, &clip),
                None => clip,
            };
            inline_clips.push(eff);
            true
        }
        Some(Kind::LayerEnd) => {
            inline_clips.pop();
            true
        }
        _ => false,
    }
}

/// Monotonic `O(1)`-amortized equivalent of
/// `always.get(always.partition_point(|&a| a < unit.start)).is_some_and(|&a| a < unit.end)`
/// for ascending `always` and non-decreasing `unit.start`.
#[inline(always)]
fn advance_always(always: &[u32], cursor: &mut usize, unit: &std::ops::Range<u32>) -> bool {
    while let Some(&a) = always.get(*cursor) {
        if a >= unit.start {
            return a < unit.end;
        }
        *cursor += 1;
    }
    false
}

/// Single-rectangle fast path for `cull_runs_into`.
fn cull_runs_single(
    instances: &[Instance],
    units: &[(std::ops::Range<u32>, [i32; 4])],
    r: [i32; 4],
    always: &[u32],
    rect_runs: &mut Vec<std::ops::Range<u32>>,
) -> bool {
    rect_runs.clear();
    let mut always_idx = 0usize;
    let mut can_bridge = false;
    let mut bridge_until = 0u32;
    let mut has_layer = false;
    let mut inline_clips: Vec<[i32; 4]> = Vec::new();
    for (unit, b) in units {
        let in_always = advance_always(always, &mut always_idx, unit);
        if step_inline_marker(instances, unit, b, &mut inline_clips) {
            can_bridge = false;
            continue;
        }
        let eff_b = match inline_clips.last() {
            Some(c) if !rect_empty(b) => rect_intersect(b, c),
            _ => *b,
        };
        let reaches = !rect_empty(&eff_b) && rect_reaches(&eff_b, &r);
        if !reaches && !in_always {
            if can_bridge
                && (unit.start > bridge_until || kind_is_gap_barrier(instances[unit.start as usize].kind()))
            {
                can_bridge = false;
            }
            continue;
        }
        if !has_layer {
            let inst = &instances[unit.start as usize];
            if inst.kind() == Some(Kind::Layer)
                && (unit.end - unit.start > 1 || !is_plain_inline_layer(inst))
            {
                has_layer = true;
            }
        }
        // A short gap of plain instances is drawn through: what's in it doesn't reach the
        // rectangle, and one draw costs less than two. Never bridge across a skipped layer,
        // backdrop blur, or effect slot (which would force `layers_reached` / pass splits).
        if can_bridge && unit.start <= bridge_until {
            if let Some(run) = rect_runs.last_mut() {
                run.end = unit.end;
            }
        } else {
            rect_runs.push(unit.clone());
        }
        can_bridge = true;
        bridge_until = unit.end.saturating_add(GAP_BRIDGE_MAX);
    }
    has_layer
}

/// Single-pass unit-outer culling for `2..=MAX_RECTS` rectangles: rejects units outside the raw
/// min/max union AABB in one check, avoids touching the 128-byte `Instance` slice when no open run
/// is within `GAP_BRIDGE_MAX`, decodes `Instance::kind()` at most once per unit, and tracks
/// `layers_reached` live (valid because skipped `Kind::Layer` units always set a gap barrier).
fn cull_runs_chunk(
    instances: &[Instance],
    units: &[(std::ops::Range<u32>, [i32; 4])],
    rects: &[[i32; 4]],
    always: &[u32],
    runs: &mut [Vec<std::ops::Range<u32>>],
) -> bool {
    debug_assert!(rects.len() >= 2 && rects.len() <= MAX_RECTS && rects.len() == runs.len());
    // Raw min/max preserves soundness even for empty or inverted `r` under `rect_reaches`.
    let mut union = rects[0];
    for r in &rects[1..] {
        union[0] = union[0].min(r[0]);
        union[1] = union[1].min(r[1]);
        union[2] = union[2].max(r[2]);
        union[3] = union[3].max(r[3]);
    }
    for rect_runs in runs.iter_mut() {
        rect_runs.clear();
    }
    let mut bridge_mask = 0u64;
    let mut bridge_until = [0u32; MAX_RECTS];
    let mut max_bridge_until = 0u32;
    let mut always_idx = 0usize;
    let mut has_layer = false;
    let mut inline_clips: Vec<[i32; 4]> = Vec::new();

    for (unit, b) in units {
        let in_always = advance_always(always, &mut always_idx, unit);
        if step_inline_marker(instances, unit, b, &mut inline_clips) {
            bridge_mask = 0;
            continue;
        }
        let eff_b = match inline_clips.last() {
            Some(c) if !rect_empty(b) => rect_intersect(b, c),
            _ => *b,
        };
        let in_union = !rect_empty(&eff_b) && rect_reaches(&eff_b, &union);
        if !in_union && !in_always {
            if bridge_mask != 0
                && (unit.start > max_bridge_until || kind_is_gap_barrier(instances[unit.start as usize].kind()))
            {
                bridge_mask = 0;
            }
            continue;
        }
        let mut any_hit = false;
        let mut kind_cached: Option<Option<Kind>> = None;
        for (k, (r, rect_runs)) in rects.iter().zip(runs.iter_mut()).enumerate() {
            let bit = 1u64 << k;
            if in_always || (!rect_empty(&eff_b) && rect_reaches(&eff_b, r)) {
                any_hit = true;
                if (bridge_mask & bit) != 0 && unit.start <= bridge_until[k] {
                    if let Some(run) = rect_runs.last_mut() {
                        run.end = unit.end;
                    }
                } else {
                    rect_runs.push(unit.clone());
                }
                bridge_mask |= bit;
                let until = unit.end.saturating_add(GAP_BRIDGE_MAX);
                bridge_until[k] = until;
                if until > max_bridge_until {
                    max_bridge_until = until;
                }
            } else if (bridge_mask & bit) != 0 {
                if unit.start > bridge_until[k] {
                    bridge_mask &= !bit;
                } else {
                    let kind = *kind_cached.get_or_insert_with(|| instances[unit.start as usize].kind());
                    if kind_is_gap_barrier(kind) {
                        bridge_mask &= !bit;
                    }
                }
            }
        }
        if any_hit && !has_layer {
            let inst = &instances[unit.start as usize];
            let kind = kind_cached.unwrap_or_else(|| inst.kind());
            if kind == Some(Kind::Layer)
                && (unit.end - unit.start > 1 || !is_plain_inline_layer(inst))
            {
                has_layer = true;
            }
        }
    }
    has_layer
}

/// Populates `runs` (one inner `Vec` per rectangle in `rects`, recycling excess inner buffers in
/// `spare`) with the unit ranges reaching each rectangle, a pixel wider still, plus any unit
/// holding one of `always` (ascending). Returns whether any emitted run contains a `Kind::Layer`.
/// `units` must hold non-overlapping ranges in ascending order (as produced by `units_into`).
pub fn cull_runs_into(
    instances: &[Instance],
    units: &[(std::ops::Range<u32>, [i32; 4])],
    rects: &[[i32; 4]],
    always: &[u32],
    runs: &mut Runs,
    spare: &mut Runs,
) -> bool {
    debug_assert!(units.windows(2).all(|w| w[0].0.end <= w[1].0.start));
    debug_assert!(units.iter().all(|(u, _)| u.start < u.end));
    debug_assert!(always.windows(2).all(|w| w[0] <= w[1]));
    while runs.len() > rects.len() && let Some(mut v) = runs.pop() {
        v.clear();
        if spare.len() < MAX_RECTS {
            spare.push(v);
        }
    }
    while runs.len() < rects.len() {
        runs.push(spare.pop().unwrap_or_default());
    }
    match rects {
        [] => false,
        [only] => cull_runs_single(instances, units, *only, always, &mut runs[0]),
        _ => {
            let mut has_layer = false;
            for (rc, runc) in rects.chunks(MAX_RECTS).zip(runs.chunks_mut(MAX_RECTS)) {
                has_layer |= if rc.len() == 1 {
                    cull_runs_single(instances, units, rc[0], always, &mut runc[0])
                } else {
                    cull_runs_chunk(instances, units, rc, always, runc)
                };
            }
            has_layer
        }
    }
}

/// For each of `rects`, runs of the units that reach it, a pixel wider still, and of any unit
/// holding one of `always` (ascending): instances whose bounds were found before they moved.
pub fn cull_runs(instances: &[Instance], units: &Units, rects: &[[i32; 4]], always: &[u32]) -> Cull {
    let mut runs = Vec::with_capacity(rects.len());
    let mut spare = Vec::new();
    let layers = cull_runs_into(instances, units, rects, always, &mut runs, &mut spare);
    (rects.iter().map(rect_to_u32).collect(), std::sync::Arc::new(runs), layers)
}

/// Patches cached per-unit bounds across `unit_blocks[skip_blocks..]`, skipping `hash_block_geom`
/// on certified leading `[0..skip_blocks)` blocks that are proven bit-identical to the cached
/// baseline. Returns `Some((dirty_blocks, skipped_blocks))` when every changed block patched in
/// place, or `None` when a layer marker changed or too many blocks dirtied (triggering a full
/// `units_into` rebuild).
pub(super) fn patch_cached_unit_blocks(
    units: &mut Units,
    unit_blocks: &mut [UnitBlock],
    instances: &[Instance],
    size: (u32, u32),
    has_layers: bool,
    skip_blocks: usize,
) -> Option<(usize, usize)> {
    let (total, w, h) = (unit_blocks.len(), size.0 as i32, size.1 as i32);
    let skip = skip_blocks.min(total);
    let start_inst = skip.saturating_mul(UNIT_BLOCK).min(instances.len());
    debug_assert!(
        instances[..start_inst]
            .chunks(UNIT_BLOCK)
            .zip(&unit_blocks[..skip])
            .all(|(block, slot)| {
                hash_block_layers(block) == slot.layer_digest
                    && hash_block_geom(block, slot.layer_digest != 0) == slot.digest
            }),
        "CullScratch skipped a leading block whose geometry or layer digest differed from cached units"
    );
    let (max_dirty, mut dirty, mut last_layer_unit) = (total.max(4) / 4, 0usize, None);
    for (rel, (block, slot)) in instances[start_inst..]
        .chunks(UNIT_BLOCK)
        .zip(unit_blocks[skip..].iter_mut())
        .enumerate()
    {
        let b = skip + rel;
        let (start, meta) = (b * UNIT_BLOCK, *slot);
        let digest = hash_block_geom(block, meta.layer_digest != 0);
        if digest == meta.digest {
            continue;
        }
        dirty += 1;
        if dirty > max_dirty || hash_block_layers(block) != meta.layer_digest {
            return None;
        }
        if !has_layers {
            for (u, inst) in units[start..start + block.len()].iter_mut().zip(block) {
                u.1 = unit_bounds(inst, w, h);
            }
        } else {
            let mut u_idx = units.partition_point(|(r, _)| r.end <= start as u32);
            let block_end = (start + block.len()) as u32;
            while let Some((range, bounds)) = units.get_mut(u_idx) {
                if range.start >= block_end {
                    break;
                }
                if range.end - range.start > 1 {
                    if last_layer_unit != Some(u_idx) {
                        *bounds = layer_scope_bounds(
                            instances,
                            range.start as usize,
                            range.end as usize,
                            w,
                            h,
                        );
                        last_layer_unit = Some(u_idx);
                    }
                } else {
                    let inst = &instances[range.start as usize];
                    *bounds = if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) {
                        [0; 4]
                    } else {
                        unit_bounds(inst, w, h)
                    };
                }
                u_idx += 1;
            }
        }
        slot.digest = digest;
    }
    Some((dirty, skip))
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;
