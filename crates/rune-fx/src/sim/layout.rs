//! Pure CPU grid layout, claiming, resize reuse, placement, and refinement heuristics.

use crate::Rect;

/// Extra unrendered frames a recently occluded fire grid is retained before eviction so brief
/// off-screen clipping or visibility toggles do not discard state and re-warm from scratch.
pub(super) const GRID_GRACE_FRAMES: u64 = 8;
/// Soft cell-count target driving the default `[MIN_CELL_PT, SOFT_MAX_CELL_PT]` cell size.
const TARGET_CELLS: f64 = 16_000.0;
/// Hard per-grid cell-count cap so oversized domains coarsen `cell` instead of growing unboundedly.
pub(super) const MAX_CELLS: u32 = 65_536;
const MIN_CELL_PT: f64 = 1.0;
const SOFT_MAX_CELL_PT: f64 = 3.0;
pub(super) const MIN_GRID_AXIS: u32 = 8;
pub(super) const MAX_GRID_AXIS: u32 = 512;
/// Maximum cell-size coarsening ratio allowed when reusing an existing grid across domain resizes
/// (e.g. animated flame height). Beyond this, a fresh grid at the ideal resolution is allocated.
const MAX_REUSE_CELL_RATIO: f64 = 1.75;
/// Maximum allocated-to-desired cell count ratio allowed when reusing a grid after shrinking.
const MAX_REUSE_AREA_RATIO: u64 = 3;
/// Consecutive frames a mismatched grid's desired size must stay unchanged before silently
/// warming a crisp replacement grid in the background.
pub(super) const REFINE_STABLE_FRAMES: u32 = 12;
/// Coarsening threshold above which a settled reused grid refines back to `desired_n`.
const REFINE_CELL_RATIO: f64 = 1.2;

const _: () = {
    assert!(MIN_GRID_AXIS * MIN_GRID_AXIS <= MAX_CELLS);
};

/// Which fire a grid serves: grids are matched by `(seed, style)` and serve one fire per frame.
/// Domain resizes within tolerance reuse the grid by scaling `cell` instead of resetting warmup.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Claim {
    pub(super) key: (u32, u32),
    /// Allocated texture dimensions `[nx, ny]` of this grid.
    pub(super) n: [u32; 2],
    /// Reference point (pt) where the fire last claimed the grid (bottom-center of `domain`, so
    /// animating flame height keeps distance at 0).
    pub(super) origin: [f32; 2],
    /// The frame it last claimed the grid.
    pub(super) used: u64,
}

impl Claim {
    /// Keep a recently occluded grid alive for `GRID_GRACE_FRAMES` missed frames so brief
    /// off-screen clipping or visibility toggles resume without re-running warmup.
    pub(super) fn alive(&self, frame: u64) -> bool {
        frame.saturating_sub(self.used) <= 1 + GRID_GRACE_FRAMES
    }
}

#[inline]
fn safe_dim(v: f32) -> f64 {
    if v.is_finite() {
        f64::from(v).max(1.0)
    } else {
        1.0
    }
}

#[inline]
pub(super) fn cell_count(n: [u32; 2]) -> u64 {
    u64::from(n[0]) * u64::from(n[1])
}

#[inline]
pub(super) fn grid_extent(n: [u32; 2], cell: f32) -> [f32; 2] {
    [n[0] as f32 * cell, n[1] as f32 * cell]
}

/// Cell size (pt) that covers `domain` using an existing grid of resolution `cand_n`, or `None`
/// when reusing `cand_n` would exceed `MAX_REUSE_CELL_RATIO` or `MAX_REUSE_AREA_RATIO`.
pub(super) fn reuse_cell(
    domain: Rect,
    cand_n: [u32; 2],
    desired_n: [u32; 2],
    desired_cell: f32,
) -> Option<f32> {
    if cand_n == desired_n {
        return Some(desired_cell);
    }
    let (w, h) = (safe_dim(domain.w), safe_dim(domain.h));
    let cell = (w / f64::from(cand_n[0]))
        .max(h / f64::from(cand_n[1]))
        .max(MIN_CELL_PT);
    let desired = f64::from(desired_cell);
    if !cell.is_finite() || !desired.is_finite() || cell > desired * MAX_REUSE_CELL_RATIO {
        return None;
    }
    if cell_count(cand_n) > cell_count(desired_n).saturating_mul(MAX_REUSE_AREA_RATIO) {
        return None;
    }
    let cell_f32 = cell as f32;
    (cell_f32.is_finite() && cell_f32 > 0.0).then_some(cell_f32)
}

#[derive(Clone, Copy)]
pub(super) struct PickQuery {
    pub(super) key: (u32, u32),
    pub(super) origin: [f32; 2],
    pub(super) domain: Rect,
    pub(super) desired_n: [u32; 2],
    pub(super) desired_cell: f32,
    pub(super) frame: u64,
    /// Require `c.n == desired_n` (used for frozen / `reduced_motion` layers so a settled 0-step
    /// pose is never stretched when resized).
    pub(super) exact_size: bool,
}

/// The grid a fire matching `q` takes this frame: an unclaimed compatible grid with the same
/// `(seed, style)`, preferring nearest origin, then exact dimension match, then recency.
/// Returns `(index, cell)` or `None` to allocate a new grid at `q.desired_n`.
pub(super) fn pick(claims: impl Iterator<Item = Claim>, q: PickQuery) -> Option<(usize, f32)> {
    let dist = |c: &Claim| {
        let (dx, dy) = (c.origin[0] - q.origin[0], c.origin[1] - q.origin[1]);
        dx * dx + dy * dy
    };
    claims
        .enumerate()
        .filter(|(_, c)| {
            c.key == q.key && c.used != q.frame && (!q.exact_size || c.n == q.desired_n)
        })
        .filter_map(|(i, c)| {
            reuse_cell(q.domain, c.n, q.desired_n, q.desired_cell).map(|cell| (i, c, cell))
        })
        .min_by(|a, b| {
            dist(&a.1)
                .total_cmp(&dist(&b.1))
                .then_with(|| (a.1.n != q.desired_n).cmp(&(b.1.n != q.desired_n)))
                .then_with(|| {
                    q.frame
                        .saturating_sub(a.1.used)
                        .cmp(&q.frame.saturating_sub(b.1.used))
                })
        })
        .map(|(i, _, cell)| (i, cell))
}

/// Placed world-space rect for a planned fire grid sampled by `fire.wgsl`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GridPlacement {
    pub index: usize,
    pub origin: [f32; 2],
    pub extent: [f32; 2],
    pub fade_w: f32,
}

/// Center horizontally and pin bottom when a reused grid's world extent exceeds `domain`, so
/// animating flame height or width does not push existing flames sideways or downward. Exact-size
/// matches return `([domain.x, domain.y], extent, domain.w)` verbatim.
pub(super) fn grid_placement(
    domain: Rect,
    n: [u32; 2],
    desired_n: [u32; 2],
    cell: f32,
) -> ([f32; 2], [f32; 2], f32) {
    let extent = grid_extent(n, cell);
    if n == desired_n {
        return ([domain.x, domain.y], extent, domain.w);
    }
    let dx = if domain.w.is_finite() && extent[0].is_finite() {
        (extent[0] - domain.w).max(0.0) * 0.5
    } else {
        0.0
    };
    let dy = if domain.h.is_finite() && extent[1].is_finite() {
        (extent[1] - domain.h).max(0.0)
    } else {
        0.0
    };
    ([domain.x - dx, domain.y - dy], extent, domain.w + 2.0 * dx)
}

/// Whether a reused grid has drifted enough from `(desired_n, desired_cell)` to refine once stable.
pub(super) fn needs_refine(n: [u32; 2], cell: f32, desired_n: [u32; 2], desired_cell: f32) -> bool {
    if n == desired_n {
        return false;
    }
    f64::from(cell) > f64::from(desired_cell) * REFINE_CELL_RATIO
        || cell_count(n).saturating_mul(2) > cell_count(desired_n).saturating_mul(3)
}

/// Remaining per-frame warmup budget for a background replacement (`live + refine <= warmup_budget`).
#[inline]
pub(super) fn refine_step_budget(warmup_budget: usize, live_steps: usize) -> usize {
    warmup_budget.saturating_sub(live_steps)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ResizeSettle {
    desired_n: [u32; 2],
    stable_frames: u32,
}

impl ResizeSettle {
    pub(super) fn observe(&mut self, desired_n: [u32; 2]) -> bool {
        if self.desired_n == desired_n {
            self.stable_frames = self.stable_frames.saturating_add(1);
        } else {
            self.desired_n = desired_n;
            self.stable_frames = 1;
        }
        self.stable_frames >= REFINE_STABLE_FRAMES
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Choose cell size (pt) and grid resolution `[nx, ny]` covering `domain`.
/// Preserves the 16k-cell target with `cell` in `[1, 3]` pt for typical domains, raising `cell`
/// above 3 pt only when needed to enforce `MAX_GRID_AXIS` and `MAX_CELLS`.
pub(super) fn grid_layout(domain: Rect) -> ([u32; 2], f32) {
    let w = safe_dim(domain.w);
    let h = safe_dim(domain.h);
    let area = w * h;
    let soft = (area / TARGET_CELLS)
        .sqrt()
        .clamp(MIN_CELL_PT, SOFT_MAX_CELL_PT);
    let area_floor = (area / f64::from(MAX_CELLS)).sqrt();
    let axis_floor = w.max(h) / f64::from(MAX_GRID_AXIS);
    let mut cell = soft.max(area_floor).max(axis_floor);
    let dims = |c: f64| -> [u32; 2] {
        [
            ((w / c).ceil() as u32).clamp(MIN_GRID_AXIS, MAX_GRID_AXIS),
            ((h / c).ceil() as u32).clamp(MIN_GRID_AXIS, MAX_GRID_AXIS),
        ]
    };
    let mut n = dims(cell);
    // `ceil` can nudge a boundary grid slightly over `MAX_CELLS` (e.g. 257×257 = 66,049).
    let max_cells = u64::from(MAX_CELLS);
    if cell_count(n) > max_cells {
        let cells = cell_count(n) as f64;
        cell *= (cells / max_cells as f64).sqrt();
        n = dims(cell);
        while cell_count(n) > max_cells {
            cell *= 1.01;
            n = dims(cell);
        }
    }
    let cell_f32 = cell as f32;
    (
        n,
        if cell_f32.is_finite() && cell_f32 > 0.0 {
            cell_f32
        } else {
            f32::MAX
        },
    )
}
