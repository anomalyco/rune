use std::ops::Range;

use super::{MAX_VISIBLE_TILES_PER_LAYER, TileGrid};
use crate::layers::{Layer, Planned};
use crate::{Instance, Kind};

/// Extra conservative device-pixel padding added around [`Instance::damage_quad_bounds`] and
/// [`Instance::clip`] when culling instances per dirty tile. Absorbs CPU-vs-GPU trig rounding on
/// rotated glyphs (matching [`Instance::pixel_bounds`]'s 1 px pad), `base_vs` float-order
/// differences, and the 0.5 px clip anti-aliasing ramp.
const TILE_CULL_PAD: f32 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TileBounds {
    /// Conservative world-space AABB `[x0, y0, x1, y1]` (finite, `x0 < x1`, `y0 < y1`).
    Box([f32; 4]),
    /// Clipped-away or empty bounds: contributes zero pixels to any tile.
    Empty,
    /// Unknown/unbounded kind or non-finite bounds: must conservatively draw in every dirty tile.
    Unbounded,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<TileBounds>() <= 20);
};

/// Computes conservative world-space bounds for a non-scope [`Instance`] inside a tiled layer.
///
/// Uses [`Instance::damage_quad_bounds`] (covering drop-shadow `3σ + 1` blur bleed, soft edges,
/// borders, banded quads, and rotated glyphs) padded by [`TILE_CULL_PAD`] and intersected with
/// finite `inst.clip` (also padded by [`TILE_CULL_PAD`]). Returns [`TileBounds::Unbounded`] for
/// any unknown/unbounded kind or non-finite coordinate so no visible pixel is ever dropped.
#[inline]
pub fn instance_tile_bounds(inst: &Instance) -> TileBounds {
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
pub fn push_run_index(runs: &mut Vec<Range<u32>>, idx: u32) {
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
pub fn has_visible_in_range(runs: &[Range<u32>], range: &Range<u32>) -> bool {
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
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
pub fn visit_dirty_tile_instances(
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
            if !matches!(
                instances[idx as usize].kind(),
                Some(Kind::Layer | Kind::LayerEnd)
            ) {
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
        let Some(dc) = col.checked_sub(grid.col_start) else {
            continue;
        };
        let Some(dr) = row.checked_sub(grid.row_start) else {
            continue;
        };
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

#[cfg(any(test, feature = "test-hooks"))]
pub fn compute_dirty_tile_runs(
    instances: &[Instance],
    plan: &[Layer],
    layer_index: usize,
    grid: &TileGrid,
    dirty_coords: &[(u32, u32)],
) -> Vec<Vec<Range<u32>>> {
    let mut out = vec![Vec::new(); dirty_coords.len()];
    visit_dirty_tile_instances(
        instances,
        plan,
        layer_index,
        grid,
        dirty_coords,
        |d, idx| {
            push_run_index(&mut out[d], idx);
        },
    );
    out
}
