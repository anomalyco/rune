//! Lazy flat-CSR coarse screen-space grid over per-frame hit vectors (`hits`, `wheel_hits`,
//! `help_hits`, `drop_hits`). Built on first point query when a list has at least
//! [`GRID_THRESHOLD`] entries, leaving paint and `PaintKeep` bulk copies untouched.
use super::*;

#[doc(hidden)] pub mod lookup;

/// Minimum hit entries before building a spatial grid; below this a linear reverse scan fits in
/// a few cache lines and allocates nothing.
#[doc(hidden)] pub const GRID_THRESHOLD: usize = 16;

/// Max 2D cells a single hit rect may replicate into before promoting to a 1D band or `overflow`.
const MAX_CELLS_PER_RECT: usize = 16;

/// Max 1D horizontal/vertical bands a wide row or tall column may replicate into before promoting
/// to `overflow`. Keeps full-width list/diff rows and full-height table columns out of `overflow`.
const MAX_BANDS_PER_RECT: usize = 4;

const MIN_DIM: usize = 8;
const MAX_DIM: usize = 64;

/// Upper entry count guaranteeing `len * MAX_CELLS_PER_RECT <= u32::MAX` for CSR offsets.
pub(super) const MAX_INDEXED_LEN: usize = (u32::MAX as usize) / MAX_CELLS_PER_RECT;

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct GridStamp {
    #[doc(hidden)] pub seq: u64,
    #[doc(hidden)] pub len: usize,
    #[doc(hidden)] pub ptr: *const (),
    #[doc(hidden)] pub viewport: [u32; 2],
    #[doc(hidden)] pub scale_bits: u32,
    #[doc(hidden)] pub turn_len: usize,
    #[doc(hidden)] pub nodes_gen: u64,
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
#[doc(hidden)] pub struct SpatialGrid {
    #[doc(hidden)] pub stamp: Option<GridStamp>,
    active: bool,
    vw: f32,
    vh: f32,
    scale_x: f32,
    scale_y: f32,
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
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub rebuilds: usize,
}

#[derive(Default)]
#[doc(hidden)] pub struct PresentIds {
    #[doc(hidden)] pub stamp: Option<(u64, usize, *const ())>,
    ids: HashSet<NodeId>,
    #[cfg(any(test, feature = "test-helpers"))]
    rebuilds: usize,
}

#[derive(Default)]
#[doc(hidden)] pub struct HitGrids {
    #[doc(hidden)] pub hits: SpatialGrid,
    #[doc(hidden)] pub wheel: SpatialGrid,
    #[doc(hidden)] pub help: SpatialGrid,
    #[doc(hidden)] pub drops: SpatialGrid,
    #[doc(hidden)] pub present_hits: PresentIds,
    #[doc(hidden)] pub presented_runs: super::presented_cursor::PresentedRunCache,
}

impl SpatialGrid {
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let u32_caps = self.cell_offsets.capacity() + self.cell_entries.capacity()
            + self.y_offsets.capacity() + self.y_entries.capacity()
            + self.x_offsets.capacity() + self.x_entries.capacity() + self.overflow.capacity();
        u32_caps.saturating_mul(size_of::<u32>())
            .saturating_add(self.scratch.capacity().saturating_mul(size_of::<Placement>()))
    }
}

impl HitGrids {
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.hits.retained_bytes()).saturating_add(self.wheel.retained_bytes())
            .saturating_add(self.help.retained_bytes()).saturating_add(self.drops.retained_bytes())
            .saturating_add(self.present_hits.ids.capacity().saturating_mul(size_of::<NodeId>() + 1))
            .saturating_add(self.presented_runs.retained_bytes())
    }
}

/// Division-free monotone non-decreasing cell coordinate in `0..count` for finite `0.0 <= v`.
#[inline(always)]
fn cell_index_fast(v: f32, scale: f32, count: usize) -> usize {
    let f = v * scale;
    if f <= 0.0 { 0 } else { (f as usize).min(count - 1) }
}

fn grid_dims(len: usize, vw: f32, vh: f32) -> (usize, usize) {
    // Small lists (16..64 entries, such as a 30-row viewport or popup menu) get a compact 8×16
    // vertical-band grid (~516 B offsets) so stacked full-width rows separate cleanly into YBands.
    if len < 64 {
        return (MIN_DIM, (MIN_DIM * 2).min(MAX_DIM));
    }
    let target = (len / 2).clamp(MIN_DIM * MIN_DIM, MAX_DIM * MAX_DIM) as f64;
    let aspect = (f64::from(vw) / f64::from(vh)).clamp(0.125, 8.0);
    let cols = (target * aspect).sqrt().round().clamp(MIN_DIM as f64, MAX_DIM as f64) as usize;
    let rows = (target / cols as f64).round().clamp(MIN_DIM as f64, MAX_DIM as f64) as usize;
    (cols, rows)
}

#[inline]
fn classify_rect(
    r: [f32; 4],
    vw: f32,
    vh: f32,
    scale_x: f32,
    scale_y: f32,
    cols: usize,
    rows: usize,
) -> Placement {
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
    // 1-ULP conservative cell margin at build time so division-free `v * scale` queries never
    // miss an entry on cell boundaries under f32 rounding or reciprocal scale error.
    let lo_x = if x0 > 0.0 { x0.next_down().max(0.0) } else { 0.0 };
    let lo_y = if y0 > 0.0 { y0.next_down().max(0.0) } else { 0.0 };
    let hi_x = x1.min(vw);
    let hi_y = y1.min(vh);
    let cx0 = cell_index_fast(lo_x, scale_x, cols);
    let cx1 = cell_index_fast(hi_x, scale_x, cols);
    let cy0 = cell_index_fast(lo_y, scale_y, rows);
    let cy1 = cell_index_fast(hi_y, scale_y, rows);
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
#[doc(hidden)] pub fn conservative_turned_bbox(t: Turn, r: [f32; 4], s: f32) -> [f32; 4] {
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

/// Result of a [`SpatialGrid::query_fast`] lookup: a single slice when at most one bucket
/// (`cell`, `y_band`, `x_band`, or `overflow`) is populated, avoiding the 4-way merge loop.
#[doc(hidden)] pub enum GridQuery<'a> {
    Single(&'a [u32]),
    Multi([&'a [u32]; 4]),
}

impl SpatialGrid {
    #[inline]
    #[doc(hidden)] pub fn is_fresh(&self, stamp: GridStamp) -> bool {
        self.stamp == Some(stamp)
    }

    #[inline]
    #[doc(hidden)] pub fn deactivate(&mut self) {
        self.active = false;
        self.stamp = None;
    }

    #[doc(hidden)] pub fn rebuild(&mut self, stamp: GridStamp, vw: f32, vh: f32, len: usize, rect_of: impl FnMut(usize) -> [f32; 4]) {
        self.rebuild_raw(vw, vh, len, rect_of);
        self.stamp = Some(stamp);
        #[cfg(any(test, feature = "test-helpers"))]
        { self.rebuilds += 1; }
    }

    #[doc(hidden)] pub fn rebuild_raw(&mut self, vw: f32, vh: f32, len: usize, mut rect_of: impl FnMut(usize) -> [f32; 4]) {
        let (cols, rows) = grid_dims(len, vw, vh);
        let num_cells = cols * rows;
        let inv_vw = 1.0 / vw;
        let inv_vh = 1.0 / vh;
        let scale_x = (cols as f32) * inv_vw;
        let scale_y = (rows as f32) * inv_vh;
        self.vw = vw;
        self.vh = vh;
        self.scale_x = scale_x;
        self.scale_y = scale_y;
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
            let p = classify_rect(rect_of(idx), vw, vh, scale_x, scale_y, cols, rows);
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
    }

    #[inline]
    #[doc(hidden)] pub fn query_slices(&self, x: f32, y: f32) -> Option<[&[u32]; 4]> {
        if !self.active || !(x >= 0.0 && y >= 0.0 && x < self.vw && y < self.vh) {
            return None;
        }
        let cx = cell_index_fast(x, self.scale_x, self.cols);
        let cy = cell_index_fast(y, self.scale_y, self.rows);
        let ci = cy * self.cols + cx;
        let cell = &self.cell_entries[self.cell_offsets[ci] as usize..self.cell_offsets[ci + 1] as usize];
        let y_band = &self.y_entries[self.y_offsets[cy] as usize..self.y_offsets[cy + 1] as usize];
        let x_band = &self.x_entries[self.x_offsets[cx] as usize..self.x_offsets[cx + 1] as usize];
        Some([cell, y_band, x_band, &self.overflow])
    }

    /// Fast query returning [`GridQuery::Single`] whenever at most one of the four buckets is
    /// non-empty at `(x, y)`, letting callers iterate a single slice directly without the 4-way
    /// tournament merge.
    #[inline]
    #[doc(hidden)] pub fn query_fast(&self, x: f32, y: f32) -> Option<GridQuery<'_>> {
        if !self.active || !(x >= 0.0 && y >= 0.0 && x < self.vw && y < self.vh) {
            return None;
        }
        if self.cell_entries.is_empty() && self.x_entries.is_empty() && self.overflow.is_empty() {
            let cy = cell_index_fast(y, self.scale_y, self.rows);
            return Some(GridQuery::Single(
                &self.y_entries[self.y_offsets[cy] as usize..self.y_offsets[cy + 1] as usize],
            ));
        }
        if self.y_entries.is_empty() && self.x_entries.is_empty() && self.overflow.is_empty() {
            let cx = cell_index_fast(x, self.scale_x, self.cols);
            let cy = cell_index_fast(y, self.scale_y, self.rows);
            let ci = cy * self.cols + cx;
            return Some(GridQuery::Single(
                &self.cell_entries[self.cell_offsets[ci] as usize..self.cell_offsets[ci + 1] as usize],
            ));
        }
        let [cell, y_band, x_band, overflow] = self.query_slices(x, y)?;
        if y_band.is_empty() && x_band.is_empty() && overflow.is_empty() {
            return Some(GridQuery::Single(cell));
        }
        if cell.is_empty() && x_band.is_empty() && overflow.is_empty() {
            return Some(GridQuery::Single(y_band));
        }
        if cell.is_empty() && y_band.is_empty() && overflow.is_empty() {
            return Some(GridQuery::Single(x_band));
        }
        if cell.is_empty() && y_band.is_empty() && x_band.is_empty() {
            return Some(GridQuery::Single(overflow));
        }
        Some(GridQuery::Multi([cell, y_band, x_band, overflow]))
    }

    /// Whether `(x, y)` and its 1-ULP neighbors map to the same grid cell (or the grid is
    /// inactive), guaranteeing non-power-of-two `x / zoom` rounding cannot miss a cell edge.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn cell_safe_for_ulp(&self, x: f32, y: f32) -> bool {
        if !self.active {
            return true;
        }
        let (x_lo, x_hi) = (x.next_down(), x.next_up());
        let (y_lo, y_hi) = (y.next_down(), y.next_up());
        if !(x_lo >= 0.0 && y_lo >= 0.0 && x_hi < self.vw && y_hi < self.vh) {
            return false;
        }
        cell_index_fast(x_lo, self.scale_x, self.cols) == cell_index_fast(x_hi, self.scale_x, self.cols)
            && cell_index_fast(y_lo, self.scale_y, self.rows) == cell_index_fast(y_hi, self.scale_y, self.rows)
    }
}

/// Walks a [`GridQuery`] in exact descending index order with a zero-merge fast-out over the
/// leading suffix of `cell` or `y_band` strictly above the maximum index of the other buckets.
#[inline]
#[doc(hidden)] pub fn find_rev_query<T>(query: GridQuery<'_>, mut f: impl FnMut(usize) -> Option<T>) -> Option<T> {
    match query {
        GridQuery::Single(indices) => {
            for &idx in indices.iter().rev() {
                if let Some(out) = f(idx as usize) {
                    return Some(out);
                }
            }
            None
        }
        GridQuery::Multi(mut slices) => {
            let [cell, y_band, x_band, overflow] = slices;
            let cell_top = cell.last().copied();
            let y_top = y_band.last().copied();
            let x_top = x_band.last().copied();
            let ov_top = overflow.last().copied();
            let x_ov_max = match (x_top, ov_top) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let cell_floor = match (y_top, x_ov_max) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            if let Some(ct) = cell_top
                && cell_floor.is_none_or(|fl| ct > fl)
            {
                let mut cutoff = cell.len();
                while cutoff > 0 {
                    let idx = cell[cutoff - 1];
                    if cell_floor.is_some_and(|fl| idx <= fl) {
                        break;
                    }
                    cutoff -= 1;
                    if let Some(out) = f(idx as usize) {
                        return Some(out);
                    }
                }
                slices[0] = &cell[..cutoff];
            } else {
                let y_floor = match (cell_top, x_ov_max) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                if let Some(yt) = y_top
                    && y_floor.is_none_or(|fl| yt > fl)
                {
                    let mut cutoff = y_band.len();
                    while cutoff > 0 {
                        let idx = y_band[cutoff - 1];
                        if y_floor.is_some_and(|fl| idx <= fl) {
                            break;
                        }
                        cutoff -= 1;
                        if let Some(out) = f(idx as usize) {
                            return Some(out);
                        }
                    }
                    slices[1] = &y_band[..cutoff];
                }
            }
            let mut cur = RevCursor::Grid(slices);
            while let Some(idx) = cur.next() {
                if let Some(out) = f(idx) {
                    return Some(out);
                }
            }
            None
        }
    }
}

/// Descending iterator over pairwise-disjoint ascending `u32` slices, or a full `0..rem` range.
#[doc(hidden)] pub enum RevCursor<'a> {
    Full(usize),
    Grid([&'a [u32]; 4]),
}

impl RevCursor<'_> {
    #[inline]
    #[doc(hidden)] pub fn next(&mut self) -> Option<usize> {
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
#[doc(hidden)] pub enum FwdCursor<'a> {
    Full { cur: usize, end: usize },
    Grid([&'a [u32]; 4]),
}

impl FwdCursor<'_> {
    #[inline]
    #[doc(hidden)] pub fn next(&mut self) -> Option<usize> {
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
#[doc(hidden)] pub enum GridKind {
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
