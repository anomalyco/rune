//! Partial-frame run culling: for each damage rectangle, the ascending unit ranges that reach it
//! (a pixel wider still), bridging short gaps of plain instances into one draw.

use super::{Cull, Instance, Kind, MAX_RECTS, Runs, Units, rect_empty, rect_to_u32};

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
    matches!(kind, Some(Kind::Layer | Kind::BackdropBlur | Kind::Effect))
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
    for (unit, b) in units {
        let in_always = advance_always(always, &mut always_idx, unit);
        let reaches = !rect_empty(b) && rect_reaches(b, &r);
        if !reaches && !in_always {
            if can_bridge
                && (unit.start > bridge_until || kind_is_gap_barrier(instances[unit.start as usize].kind()))
            {
                can_bridge = false;
            }
            continue;
        }
        if !has_layer && instances[unit.start as usize].kind() == Some(Kind::Layer) {
            has_layer = true;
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

    for (unit, b) in units {
        let in_always = advance_always(always, &mut always_idx, unit);
        let in_union = !rect_empty(b) && rect_reaches(b, &union);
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
            if in_always || rect_reaches(b, r) {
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
            let kind = kind_cached.unwrap_or_else(|| instances[unit.start as usize].kind());
            if kind == Some(Kind::Layer) {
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
