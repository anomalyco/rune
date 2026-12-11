//! Lazy flat-CSR coarse screen-space grid over per-frame hit vectors (`hits`, `wheel_hits`,
//! `help_hits`, `drop_hits`). Built on first point query when a list has at least
//! [`GRID_THRESHOLD`] entries, leaving paint and `PaintKeep` bulk copies untouched.
use super::*;

mod lookup;

/// Minimum hit entries before building a spatial grid; below this a linear reverse scan fits in
/// a few cache lines and allocates nothing.
pub(super) const GRID_THRESHOLD: usize = 64;

/// Max 2D cells a single hit rect may replicate into before promoting to a 1D band or `overflow`.
const MAX_CELLS_PER_RECT: usize = 16;

/// Max 1D horizontal/vertical bands a wide row or tall column may replicate into before promoting
/// to `overflow`. Keeps full-width list/diff rows and full-height table columns out of `overflow`.
const MAX_BANDS_PER_RECT: usize = 4;

const MIN_DIM: usize = 8;
const MAX_DIM: usize = 64;

/// Upper entry count guaranteeing `len * MAX_CELLS_PER_RECT <= u32::MAX` for CSR offsets.
const MAX_INDEXED_LEN: usize = (u32::MAX as usize) / MAX_CELLS_PER_RECT;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct GridStamp {
    pub(super) seq: u64,
    pub(super) len: usize,
    pub(super) ptr: *const (),
    pub(super) viewport: [u32; 2],
    pub(super) scale_bits: u32,
    pub(super) turn_len: usize,
    pub(super) nodes_gen: u64,
}

#[derive(Clone, Copy)]
enum Placement {
    Skip,
    Overflow,
    YBand(u8, u8),
    XBand(u8, u8),
    Cells(u8, u8, u8, u8),
}

#[derive(Default)]
pub(super) struct SpatialGrid {
    pub(super) stamp: Option<GridStamp>,
    active: bool,
    vw: f32,
    vh: f32,
    cols: usize,
    rows: usize,
    cell_offsets: Vec<u32>,
    cell_entries: Vec<u32>,
    y_offsets: Vec<u32>,
    y_entries: Vec<u32>,
    x_offsets: Vec<u32>,
    x_entries: Vec<u32>,
    overflow: Vec<u32>,
    scratch: Vec<Placement>,
    #[cfg(test)]
    pub(super) rebuilds: usize,
}

#[derive(Default)]
pub(super) struct PresentIds {
    pub(super) stamp: Option<(u64, usize, *const ())>,
    ids: HashSet<NodeId>,
    #[cfg(test)]
    rebuilds: usize,
}

#[derive(Default)]
pub(super) struct HitGrids {
    pub(super) hits: SpatialGrid,
    pub(super) wheel: SpatialGrid,
    pub(super) help: SpatialGrid,
    pub(super) drops: SpatialGrid,
    pub(super) present_hits: PresentIds,
    pub(super) presented_runs: super::presented_cursor::PresentedRunCache,
}

impl SpatialGrid {
    fn retained_bytes(&self) -> usize {
        let u32_caps = self.cell_offsets.capacity() + self.cell_entries.capacity()
            + self.y_offsets.capacity() + self.y_entries.capacity()
            + self.x_offsets.capacity() + self.x_entries.capacity() + self.overflow.capacity();
        u32_caps.saturating_mul(size_of::<u32>())
            .saturating_add(self.scratch.capacity().saturating_mul(size_of::<Placement>()))
    }
}

impl HitGrids {
    pub(super) fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.hits.retained_bytes()).saturating_add(self.wheel.retained_bytes())
            .saturating_add(self.help.retained_bytes()).saturating_add(self.drops.retained_bytes())
            .saturating_add(self.present_hits.ids.capacity().saturating_mul(size_of::<NodeId>() + 1))
            .saturating_add(self.presented_runs.retained_bytes())
    }
}

/// Largest `f32` strictly less than positive finite `v`.
#[inline]
fn prev_f32_positive(v: f32) -> f32 {
    debug_assert!(v > 0.0 && v.is_finite());
    f32::from_bits(v.to_bits() - 1)
}

/// Monotone non-decreasing cell coordinate in `0..count` for finite `0.0 <= v <= max_v`.
#[inline]
fn cell_index(v: f32, max_v: f32, count: usize) -> usize {
    let f = (f64::from(v) * (count as f64) / f64::from(max_v)).floor();
    if f <= 0.0 { 0 } else { (f as usize).min(count - 1) }
}

fn grid_dims(len: usize, vw: f32, vh: f32) -> (usize, usize) {
    let target = (len / 2).clamp(MIN_DIM * MIN_DIM, MAX_DIM * MAX_DIM) as f64;
    let aspect = (f64::from(vw) / f64::from(vh)).clamp(0.125, 8.0);
    let cols = (target * aspect).sqrt().round().clamp(MIN_DIM as f64, MAX_DIM as f64) as usize;
    let rows = (target / cols as f64).round().clamp(MIN_DIM as f64, MAX_DIM as f64) as usize;
    (cols, rows)
}

#[inline]
fn classify_rect(r: [f32; 4], vw: f32, vh: f32, cols: usize, rows: usize) -> Placement {
    let [x0, y0, x1, y1] = r;
    if !(x0 < x1 && y0 < y1) {
        return Placement::Skip;
    }
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return Placement::Overflow;
    }
    if x1 <= 0.0 || x0 >= vw || y1 <= 0.0 || y0 >= vh {
        return Placement::Skip;
    }
    let lo_x = if x0 > 0.0 { x0 } else { 0.0 };
    let lo_y = if y0 > 0.0 { y0 } else { 0.0 };
    let hi_x = prev_f32_positive(x1.min(vw));
    let hi_y = prev_f32_positive(y1.min(vh));
    let cx0 = cell_index(lo_x, vw, cols);
    let cx1 = cell_index(hi_x, vw, cols);
    let cy0 = cell_index(lo_y, vh, rows);
    let cy1 = cell_index(hi_y, vh, rows);
    let span_x = cx1 - cx0 + 1;
    let span_y = cy1 - cy0 + 1;
    if span_x * span_y <= MAX_CELLS_PER_RECT {
        Placement::Cells(cx0 as u8, cy0 as u8, cx1 as u8, cy1 as u8)
    } else if span_y <= MAX_BANDS_PER_RECT {
        Placement::YBand(cy0 as u8, cy1 as u8)
    } else if span_x <= MAX_BANDS_PER_RECT {
        Placement::XBand(cx0 as u8, cx1 as u8)
    } else {
        Placement::Overflow
    }
}

fn prefix_sum(offsets: &mut [u32], buckets: usize) -> usize {
    let mut sum = 0u32;
    for slot in &mut offsets[..buckets] {
        let count = *slot;
        *slot = sum;
        sum += count;
    }
    offsets[buckets] = sum;
    sum as usize
}

/// Conservative upright screen-space bounding box (in logical points) guaranteed to contain every
/// point `(x, y)` where `contains(t.outer_clip / s, x, y)` and
/// `contains(r, t.unturn([x * s, y * s]) / s)` (padded against f32 rotation rounding).
pub(super) fn conservative_turned_bbox(t: Turn, r: [f32; 4], s: f32) -> [f32; 4] {
    if !(r[0] < r[2] && r[1] < r[3]) || t.is_singular() {
        return [0.0; 4];
    }
    if !(s > 0.0 && s.is_finite()) {
        return [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY];
    }
    let outer = t.outer_clip.map(|v| v / s);
    if !(outer[0] < outer[2] && outer[1] < outer[3]) {
        return [0.0; 4];
    }
    let b = t.bbox(r.map(|v| v * s)).map(|v| v / s);
    if !b.iter().all(|v| v.is_finite()) {
        return outer;
    }
    let max_abs = b.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let pad = 1.0f32.max(max_abs * 1e-4);
    intersect([b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad], outer)
}

impl SpatialGrid {
    #[inline]
    fn is_fresh(&self, stamp: GridStamp) -> bool {
        self.stamp == Some(stamp)
    }

    fn rebuild(&mut self, stamp: GridStamp, vw: f32, vh: f32, len: usize, mut rect_of: impl FnMut(usize) -> [f32; 4]) {
        let (cols, rows) = grid_dims(len, vw, vh);
        let num_cells = cols * rows;
        self.vw = vw;
        self.vh = vh;
        self.cols = cols;
        self.rows = rows;
        self.cell_offsets.clear();
        self.cell_offsets.resize(num_cells + 1, 0);
        self.y_offsets.clear();
        self.y_offsets.resize(rows + 1, 0);
        self.x_offsets.clear();
        self.x_offsets.resize(cols + 1, 0);
        self.overflow.clear();
        self.scratch.clear();
        self.scratch.reserve(len);

        for idx in 0..len {
            let p = classify_rect(rect_of(idx), vw, vh, cols, rows);
            self.scratch.push(p);
            match p {
                Placement::Skip => {}
                Placement::Overflow => self.overflow.push(idx as u32),
                Placement::YBand(cy0, cy1) => {
                    for slot in &mut self.y_offsets[cy0 as usize..=cy1 as usize] {
                        *slot += 1;
                    }
                }
                Placement::XBand(cx0, cx1) => {
                    for slot in &mut self.x_offsets[cx0 as usize..=cx1 as usize] {
                        *slot += 1;
                    }
                }
                Placement::Cells(cx0, cy0, cx1, cy1) => {
                    for cy in cy0 as usize..=cy1 as usize {
                        let base = cy * cols;
                        for slot in &mut self.cell_offsets[base + cx0 as usize..=base + cx1 as usize] {
                            *slot += 1;
                        }
                    }
                }
            }
        }

        let cell_total = prefix_sum(&mut self.cell_offsets, num_cells);
        let y_total = prefix_sum(&mut self.y_offsets, rows);
        let x_total = prefix_sum(&mut self.x_offsets, cols);
        self.cell_entries.resize(cell_total, 0);
        self.y_entries.resize(y_total, 0);
        self.x_entries.resize(x_total, 0);

        for (idx, &p) in self.scratch.iter().enumerate() {
            let id = idx as u32;
            match p {
                Placement::Skip | Placement::Overflow => {}
                Placement::YBand(cy0, cy1) => {
                    for slot in &mut self.y_offsets[cy0 as usize..=cy1 as usize] {
                        self.y_entries[*slot as usize] = id;
                        *slot += 1;
                    }
                }
                Placement::XBand(cx0, cx1) => {
                    for slot in &mut self.x_offsets[cx0 as usize..=cx1 as usize] {
                        self.x_entries[*slot as usize] = id;
                        *slot += 1;
                    }
                }
                Placement::Cells(cx0, cy0, cx1, cy1) => {
                    for cy in cy0 as usize..=cy1 as usize {
                        let base = cy * cols;
                        for slot in &mut self.cell_offsets[base + cx0 as usize..=base + cx1 as usize] {
                            self.cell_entries[*slot as usize] = id;
                            *slot += 1;
                        }
                    }
                }
            }
        }

        self.cell_offsets.copy_within(0..num_cells, 1);
        self.cell_offsets[0] = 0;
        self.y_offsets.copy_within(0..rows, 1);
        self.y_offsets[0] = 0;
        self.x_offsets.copy_within(0..cols, 1);
        self.x_offsets[0] = 0;

        self.active = true;
        self.stamp = Some(stamp);
        #[cfg(test)]
        { self.rebuilds += 1; }
    }

    #[inline]
    pub(super) fn query_slices(&self, x: f32, y: f32) -> Option<[&[u32]; 4]> {
        if !self.active || !(x >= 0.0 && y >= 0.0 && x < self.vw && y < self.vh) {
            return None;
        }
        let cx = cell_index(x, self.vw, self.cols);
        let cy = cell_index(y, self.vh, self.rows);
        let ci = cy * self.cols + cx;
        let cell = &self.cell_entries[self.cell_offsets[ci] as usize..self.cell_offsets[ci + 1] as usize];
        let y_band = &self.y_entries[self.y_offsets[cy] as usize..self.y_offsets[cy + 1] as usize];
        let x_band = &self.x_entries[self.x_offsets[cx] as usize..self.x_offsets[cx + 1] as usize];
        Some([cell, y_band, x_band, &self.overflow])
    }

    /// Whether `(x, y)` and its 1-ULP neighbors map to the same grid cell (or the grid is
    /// inactive), guaranteeing non-power-of-two `x / zoom` rounding cannot miss a cell edge.
    #[cfg(target_os = "windows")]
    #[inline]
    pub(super) fn cell_safe_for_ulp(&self, x: f32, y: f32) -> bool {
        if !self.active {
            return true;
        }
        let (x_lo, x_hi) = (x.next_down(), x.next_up());
        let (y_lo, y_hi) = (y.next_down(), y.next_up());
        if !(x_lo >= 0.0 && y_lo >= 0.0 && x_hi < self.vw && y_hi < self.vh) {
            return false;
        }
        cell_index(x_lo, self.vw, self.cols) == cell_index(x_hi, self.vw, self.cols)
            && cell_index(y_lo, self.vh, self.rows) == cell_index(y_hi, self.vh, self.rows)
    }
}

/// Descending iterator over pairwise-disjoint ascending `u32` slices, or a full `0..rem` range.
pub(super) enum RevCursor<'a> {
    Full(usize),
    Grid([&'a [u32]; 4]),
}

impl RevCursor<'_> {
    #[inline]
    pub(super) fn next(&mut self) -> Option<usize> {
        match self {
            Self::Full(rem) => {
                if *rem == 0 { return None; }
                *rem -= 1;
                Some(*rem)
            }
            Self::Grid(slices) => {
                let mut best_slot = 0usize;
                let mut best_val: Option<u32> = None;
                for (s, slice) in slices.iter().enumerate() {
                    if let Some(&v) = slice.last()
                        && best_val.is_none_or(|b| v > b)
                    {
                        best_val = Some(v);
                        best_slot = s;
                    }
                }
                let v = best_val?;
                let sl = &mut slices[best_slot];
                *sl = &sl[..sl.len() - 1];
                Some(v as usize)
            }
        }
    }
}

/// Ascending iterator over pairwise-disjoint ascending `u32` slices.
#[inline]
fn pop_min(slices: &mut [&[u32]; 4]) -> Option<usize> {
    let mut best_slot = 0usize;
    let mut best_val: Option<u32> = None;
    for (s, slice) in slices.iter().enumerate() {
        if let Some(&v) = slice.first()
            && best_val.is_none_or(|b| v < b)
        {
            best_val = Some(v);
            best_slot = s;
        }
    }
    let v = best_val?;
    let sl = &mut slices[best_slot];
    *sl = &sl[1..];
    Some(v as usize)
}

/// Ascending iterator over pairwise-disjoint ascending `u32` slices, or a full `cur..end` range.
pub(super) enum FwdCursor<'a> {
    Full { cur: usize, end: usize },
    Grid([&'a [u32]; 4]),
}

impl FwdCursor<'_> {
    #[inline]
    pub(super) fn next(&mut self) -> Option<usize> {
        match self {
            Self::Full { cur, end } => {
                if *cur >= *end { return None; }
                let idx = *cur;
                *cur += 1;
                Some(idx)
            }
            Self::Grid(slices) => pop_min(slices),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum GridKind {
    Hits,
    Wheel,
    Help,
    Drops,
}

impl HitGrids {
    #[inline]
    fn get(&self, kind: GridKind) -> &SpatialGrid {
        match kind {
            GridKind::Hits => &self.hits,
            GridKind::Wheel => &self.wheel,
            GridKind::Help => &self.help,
            GridKind::Drops => &self.drops,
        }
    }

    #[inline]
    fn get_mut(&mut self, kind: GridKind) -> &mut SpatialGrid {
        match kind {
            GridKind::Hits => &mut self.hits,
            GridKind::Wheel => &mut self.wheel,
            GridKind::Help => &mut self.help,
            GridKind::Drops => &mut self.drops,
        }
    }
}
