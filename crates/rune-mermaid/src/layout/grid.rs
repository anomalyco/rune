//! Uniform 2D CSR spatial grid over axis-aligned boxes `[x0, y0, x1, y1]`, used by
//! [`super::route`], [`super::connector`], [`super::draw`], and [`crate::canvas::hover`] to bound
//! obstacle queries on large layered diagrams.

/// Item count at or below which [`Grid::new_mapped`] skips building cells and yields `0..len`
/// directly with zero heap allocations.
const FLAT_LIMIT: usize = 16;

/// Maximum grid resolution along `x` and `y`.
const MAX_NX: usize = 64;
const MAX_NY: usize = 128;

/// Maximum ratio of cell entries to indexed items allowed by [`Grid::try_new_indexed`]; above
/// this, boxes overlap too broadly for a uniform grid to prune and callers fall back to scanning.
const MAX_ENTRIES_PER_ITEM: usize = 16;

#[inline]
pub(crate) fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

/// Summary of the rows, cells, and raw cell entries covered by one [`Grid::query`] rectangle.
#[derive(Clone, Copy)]
pub(crate) struct QuerySpan {
    pub(crate) rows: usize,
    pub(crate) cells: usize,
    pub(crate) entries: usize,
}

/// Uniform 2D CSR grid over axis-aligned boxes `[x0, y0, x1, y1]`.
///
/// When `nx == 0`, the grid is either empty (`flat_len == 0`) or stores no cell arrays and yields
/// `0..flat_len` directly (used only when every item is finite and non-inverted so non-finite
/// exclusion in [`Grid::new_mapped`] is preserved).
pub(crate) struct Grid {
    min: [f32; 2],
    max: [f32; 2],
    inv_cell: [f32; 2],
    nx: usize,
    ny: usize,
    flat_len: usize,
    offsets: Vec<usize>,
    entries: Vec<usize>,
}

impl Grid {
    fn empty() -> Self {
        Self {
            min: [0.0; 2],
            max: [0.0; 2],
            inv_cell: [1.0; 2],
            nx: 0,
            ny: 0,
            flat_len: 0,
            offsets: Vec::new(),
            entries: Vec::new(),
        }
    }

    pub(crate) fn new(boxes: &[[f32; 4]]) -> Self {
        Self::new_mapped(boxes, |b| *b)
    }

    pub(crate) fn new_mapped<T>(items: &[T], rect: impl Fn(&T) -> [f32; 4]) -> Self {
        Self::build_indexed(items.len(), false, |idx| rect(&items[idx])).unwrap_or_else(Self::empty)
    }

    /// Builds a strict indexed grid over `0..len` without copying rects, returning `None` if any
    /// box is non-finite or inverted, the domain span overflows `f32`, or overlapping boxes exceed
    /// `len * 16` cell entries (so callers fall back to a linear scan).
    pub(crate) fn try_new_indexed(len: usize, rect: impl Fn(usize) -> [f32; 4]) -> Option<Self> {
        Self::build_indexed(len, true, rect)
    }

    fn build_indexed(len: usize, strict: bool, rect: impl Fn(usize) -> [f32; 4]) -> Option<Self> {
        if len == 0 {
            return Some(Self::empty());
        }
        let mut min = [f32::MAX; 2];
        let mut max = [f32::MIN; 2];
        let mut finite = 0usize;
        let mut flat_ok = !strict && len <= FLAT_LIMIT;
        for idx in 0..len {
            let b = rect(idx);
            if !is_finite_rect(b) {
                if strict {
                    return None;
                }
                flat_ok = false;
                continue;
            }
            if b[0] > b[2] || b[1] > b[3] {
                if strict {
                    return None;
                }
                flat_ok = false;
            }
            min = [min[0].min(b[0]), min[1].min(b[1])];
            max = [max[0].max(b[2]), max[1].max(b[3])];
            finite += 1;
        }
        if finite == 0 || min[0] > max[0] {
            return Some(Self::empty());
        }
        if flat_ok {
            return Some(Self {
                min,
                max,
                inv_cell: [1.0; 2],
                nx: 0,
                ny: 0,
                flat_len: len,
                offsets: Vec::new(),
                entries: Vec::new(),
            });
        }
        let w = (max[0] - min[0]).max(1.0);
        let h = (max[1] - min[1]).max(1.0);
        let (nx, ny) = if w.is_finite() && h.is_finite() { grid_dims(w, h, finite) } else { (1, 1) };
        let inv = [1.0 / (w / nx as f32).max(1.0), 1.0 / (h / ny as f32).max(1.0)];
        let usable = w.is_finite() && h.is_finite() && inv[0].is_normal() && inv[1].is_normal() && inv[0] > 0.0 && inv[1] > 0.0;
        let (nx, ny, inv_cell) = if usable {
            (nx, ny, inv)
        } else if strict {
            return None;
        } else {
            (1, 1, [0.0, 0.0])
        };
        let cells = nx * ny;
        let mut offsets = vec![0usize; cells + 1];
        for idx in 0..len {
            let b = rect(idx);
            if !is_finite_rect(b) {
                continue;
            }
            let (cx0, cx1, cy0, cy1) = cell_range(b, min, inv_cell, nx, ny);
            if cx0 > cx1 || cy0 > cy1 {
                continue;
            }
            for cy in cy0..=cy1 {
                let row = cy * nx;
                for slot in &mut offsets[row + cx0 + 1..=row + cx1 + 1] {
                    *slot += 1;
                }
            }
        }
        for i in 1..=cells {
            offsets[i] += offsets[i - 1];
        }
        let total = offsets[cells];
        if strict && total > len.saturating_mul(MAX_ENTRIES_PER_ITEM) {
            return None;
        }
        let mut entries = vec![0usize; total];
        if total > 0 {
            for idx in 0..len {
                let b = rect(idx);
                if !is_finite_rect(b) {
                    continue;
                }
                let (cx0, cx1, cy0, cy1) = cell_range(b, min, inv_cell, nx, ny);
                if cx0 > cx1 || cy0 > cy1 {
                    continue;
                }
                for cy in cy0..=cy1 {
                    let row = cy * nx;
                    for slot in &mut offsets[row + cx0..=row + cx1] {
                        entries[*slot] = idx;
                        *slot += 1;
                    }
                }
            }
            offsets.copy_within(0..cells, 1);
            offsets[0] = 0;
        }
        Some(Self { min, max, inv_cell, nx, ny, flat_len: 0, offsets, entries })
    }

    #[inline]
    fn misses(&self, q: [f32; 4]) -> bool {
        (self.nx == 0 && self.flat_len == 0)
            || q[2] < self.min[0]
            || q[0] > self.max[0]
            || q[3] < self.min[1]
            || q[1] > self.max[1]
    }

    /// Largest absolute coordinate among the grid's indexed bounds (`0.0` when empty).
    #[inline]
    pub(crate) fn max_abs(&self) -> f32 {
        self.min[0].abs().max(self.min[1].abs()).max(self.max[0].abs()).max(self.max[1].abs())
    }

    /// Counts rows, cells, and raw cell entries overlapped by `q` using one prefix-sum difference
    /// per covered row. `entries` matches the exact number of callbacks [`Self::query`] invokes.
    pub(crate) fn query_span(&self, q: [f32; 4]) -> QuerySpan {
        if self.misses(q) {
            return QuerySpan { rows: 0, cells: 0, entries: 0 };
        }
        if self.nx == 0 {
            return QuerySpan { rows: 0, cells: 0, entries: self.flat_len };
        }
        let (cx0, cx1, cy0, cy1) = cell_range(q, self.min, self.inv_cell, self.nx, self.ny);
        if cx0 > cx1 || cy0 > cy1 {
            return QuerySpan { rows: 0, cells: 0, entries: 0 };
        }
        let rows = cy1 - cy0 + 1;
        let cells = rows * (cx1 - cx0 + 1);
        let mut entries = 0usize;
        for cy in cy0..=cy1 {
            let row = cy * self.nx;
            entries += self.offsets[row + cx1 + 1] - self.offsets[row + cx0];
        }
        QuerySpan { rows, cells, entries }
    }

    pub(crate) fn query(&self, q: [f32; 4], mut f: impl FnMut(usize)) {
        if self.misses(q) {
            return;
        }
        if self.nx == 0 {
            for idx in 0..self.flat_len {
                f(idx);
            }
            return;
        }
        let (cx0, cx1, cy0, cy1) = cell_range(q, self.min, self.inv_cell, self.nx, self.ny);
        if cx0 > cx1 || cy0 > cy1 {
            return;
        }
        for cy in cy0..=cy1 {
            let row = cy * self.nx;
            for &idx in &self.entries[self.offsets[row + cx0]..self.offsets[row + cx1 + 1]] {
                f(idx);
            }
        }
    }

    /// Returns `true` as soon as `f` accepts any candidate in a cell overlapped by `q`.
    pub(crate) fn query_any(&self, q: [f32; 4], mut f: impl FnMut(usize) -> bool) -> bool {
        if self.misses(q) {
            return false;
        }
        if self.nx == 0 {
            return (0..self.flat_len).any(f);
        }
        let (cx0, cx1, cy0, cy1) = cell_range(q, self.min, self.inv_cell, self.nx, self.ny);
        if cx0 > cx1 || cy0 > cy1 {
            return false;
        }
        for cy in cy0..=cy1 {
            let row = cy * self.nx;
            for &idx in &self.entries[self.offsets[row + cx0]..self.offsets[row + cx1 + 1]] {
                if f(idx) {
                    return true;
                }
            }
        }
        false
    }
}

#[inline]
fn is_finite_rect(b: [f32; 4]) -> bool {
    b[0].is_finite() && b[1].is_finite() && b[2].is_finite() && b[3].is_finite()
}

fn grid_dims(w: f32, h: f32, count: usize) -> (usize, usize) {
    let mut nx = ((w / 128.0).ceil() as usize).clamp(1, MAX_NX);
    let mut ny = ((h / 128.0).ceil() as usize).clamp(1, MAX_NY);
    let max_cells = count.saturating_mul(4).clamp(16, MAX_NX * MAX_NY);
    while nx * ny > max_cells {
        if ny >= nx && ny > 1 {
            ny = ny.div_ceil(2);
        } else {
            nx = nx.div_ceil(2);
        }
    }
    (nx, ny)
}

#[inline]
fn cell_range(b: [f32; 4], min: [f32; 2], inv_cell: [f32; 2], nx: usize, ny: usize) -> (usize, usize, usize, usize) {
    let max_x = nx as isize - 1;
    let max_y = ny as isize - 1;
    let cx0 = (((b[0] - min[0]) * inv_cell[0]).floor() as isize).clamp(0, max_x) as usize;
    let cx1 = (((b[2] - min[0]) * inv_cell[0]).floor() as isize).clamp(0, max_x) as usize;
    let cy0 = (((b[1] - min[1]) * inv_cell[1]).floor() as isize).clamp(0, max_y) as usize;
    let cy1 = (((b[3] - min[1]) * inv_cell[1]).floor() as isize).clamp(0, max_y) as usize;
    (cx0, cx1, cy0, cy1)
}
