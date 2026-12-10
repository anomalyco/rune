//! Lazy flat-CSR coarse screen-space grid over per-frame hit vectors (`hits`, `wheel_hits`,
//! `help_hits`, `drop_hits`). Built on first point query when a list has at least
//! [`GRID_THRESHOLD`] entries, leaving paint and `PaintKeep` bulk copies untouched.
use std::ops::ControlFlow;

use super::*;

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

impl RuntimeCore {
    #[inline]
    pub(super) fn should_use_grid(&self, len: usize, x: f32, y: f32) -> bool {
        let (vw, vh) = self.viewport;
        len >= GRID_THRESHOLD
            && len <= MAX_INDEXED_LEN
            && vw > 0.0
            && vh > 0.0
            && vw.is_finite()
            && vh.is_finite()
            && x >= 0.0
            && y >= 0.0
            && x < vw
            && y < vh
    }

    #[inline]
    fn grid_stamp<T>(&self, slice: &[T]) -> GridStamp {
        GridStamp {
            seq: self.hit.grid_seq(),
            len: slice.len(),
            ptr: slice.as_ptr().cast(),
            viewport: [self.viewport.0.to_bits(), self.viewport.1.to_bits()],
            scale_bits: self.env.scale.to_bits(),
            turn_len: self.paint.turn_scratch.len(),
            nodes_gen: self.tree.nodes_gen(),
        }
    }

    #[inline]
    fn conservative_hit_rect(&self, id: NodeId, r: [f32; 4]) -> [f32; 4] {
        let Some(&i) = self.tree.node_index.get(&id) else { return r };
        let Some(t) = self.turn_of(i) else { return r };
        conservative_turned_bbox(t, r, self.env.scale)
    }

    pub(super) fn ensure_grid<T>(&self, kind: GridKind, slice: &[T], mut entry_of: impl FnMut(&T) -> (NodeId, [f32; 4])) {
        let stamp = self.grid_stamp(slice);
        let fresh = self.hit.grids.borrow().as_deref().is_some_and(|g| g.get(kind).is_fresh(stamp));
        if fresh {
            return;
        }
        let (vw, vh) = self.viewport;
        let turned = !self.paint.turn_scratch.is_empty();
        let mut slot = self.hit.grids.borrow_mut();
        let grids = slot.get_or_insert_with(|| Box::new(HitGrids::default()));
        let grid = grids.get_mut(kind);
        if !turned {
            grid.rebuild(stamp, vw, vh, slice.len(), |idx| entry_of(&slice[idx]).1);
        } else {
            grid.rebuild(stamp, vw, vh, slice.len(), |idx| {
                let (id, r) = entry_of(&slice[idx]);
                self.conservative_hit_rect(id, r)
            });
        }
    }

    /// Shared reverse-order query helper over `slice` backed by `SpatialGrid` when above threshold.
    #[inline]
    fn find_rev_in_grid<E, T>(
        &self,
        kind: GridKind,
        slice: &[E],
        x: f32,
        y: f32,
        entry_of: impl FnMut(&E) -> (NodeId, [f32; 4]),
        mut f: impl FnMut(usize, &E) -> Option<T>,
    ) -> Option<T> {
        if !self.should_use_grid(slice.len(), x, y) {
            return slice.iter().enumerate().rev().find_map(|(k, e)| f(k, e));
        }
        self.ensure_grid(kind, slice, entry_of);
        let borrow = self.hit.grids.borrow();
        let Some(slices) = borrow.as_deref().and_then(|g| g.get(kind).query_slices(x, y)) else {
            drop(borrow);
            return slice.iter().enumerate().rev().find_map(|(k, e)| f(k, e));
        };
        let mut cur = RevCursor::Grid(slices);
        while let Some(idx) = cur.next() {
            if let Some(out) = f(idx, &slice[idx]) {
                return Some(out);
            }
        }
        None
    }

    #[inline]
    pub(super) fn find_base_hit_index_at<T>(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        self.find_rev_in_grid(GridKind::Hits, &self.hit.hits, x, y, |&e| e, |k, &(id, r)| f(k, id, r))
    }

    #[inline]
    pub(super) fn for_each_base_hit_at(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4])) {
        let slice = &self.hit.hits;
        if !self.should_use_grid(slice.len(), x, y) {
            for &(id, r) in slice { f(id, r); }
            return;
        }
        self.ensure_grid(GridKind::Hits, slice, |&e| e);
        let borrow = self.hit.grids.borrow();
        let Some(mut slices) = borrow.as_deref().and_then(|g| g.hits.query_slices(x, y)) else {
            drop(borrow);
            for &(id, r) in slice { f(id, r); }
            return;
        };
        while let Some(idx) = pop_min(&mut slices) {
            let (id, r) = slice[idx];
            f(id, r);
        }
    }

    /// Walks `hits` matching `(x, y)` in reverse paint order, returning the first `Some(T)`.
    #[inline]
    pub(in crate::runtime) fn find_hit_at<T>(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        if self.paint.has_active_retained_layers() { return self.find_hit_with_presented(x, y, |_, id, r| f(id, r)); }
        self.find_base_hit_index_at(x, y, |_, id, r| f(id, r))
    }

    /// Walks `hits` matching `(x, y)` in reverse paint order with each entry's index.
    #[inline]
    pub(in crate::runtime::input) fn find_hit_index_at<T>(&self, x: f32, y: f32, f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        if self.paint.has_active_retained_layers() { return self.find_hit_with_presented(x, y, f); }
        self.find_base_hit_index_at(x, y, f)
    }

    /// Topmost hit `NodeId` containing `(x, y)`.
    #[inline]
    pub(in crate::runtime) fn top_hit_id_at(&self, x: f32, y: f32) -> Option<NodeId> {
        self.find_hit_at(x, y, |id, r| self.hit_contains(id, r, x, y).then_some(id))
    }

    /// Index and `NodeId` of the topmost hit containing `(x, y)`.
    #[inline]
    pub(in crate::runtime) fn top_hit_index_at(&self, x: f32, y: f32) -> Option<(usize, NodeId)> {
        self.find_hit_index_at(x, y, |k, id, r| self.hit_contains(id, r, x, y).then_some((k, id)))
    }

    /// Visits `hits` candidates at `(x, y)` in reverse paint order until `Break`.
    #[inline]
    pub(super) fn for_each_hit_rev_at(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4]) -> ControlFlow<()>) {
        if self.paint.has_active_retained_layers() { self.for_each_hit_rev_with_presented(x, y, f); return; }
        let _ = self.find_base_hit_index_at(x, y, |_, id, r| match f(id, r) {
            ControlFlow::Continue(()) => None,
            ControlFlow::Break(()) => Some(()),
        });
    }

    /// Visits `hits` candidates at `(x, y)` in ascending paint order.
    #[inline]
    pub(in crate::runtime::input) fn for_each_hit_at(&self, x: f32, y: f32, f: impl FnMut(NodeId, [f32; 4])) {
        if self.paint.has_active_retained_layers() { self.for_each_hit_with_presented(x, y, f); return; }
        self.for_each_base_hit_at(x, y, f);
    }

    /// Walks `wheel_hits` matching `(x, y)` in reverse paint order, returning the first `Some(T)`.
    #[inline]
    pub(in crate::runtime) fn find_wheel_hit_at<T>(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        if self.paint.has_active_retained_layers() { return self.find_wheel_hit_with_presented(x, y, f); }
        self.find_rev_in_grid(GridKind::Wheel, &self.hit.wheel_hits, x, y, |&e| e, |_, &(id, r)| f(id, r))
    }

    /// Topmost `help_hits` entry at `(x, y)` satisfying `contains`.
    #[inline]
    pub(in crate::runtime) fn top_help_at(
        &self,
        x: f32,
        y: f32,
        mut contains: impl FnMut(NodeId, [f32; 4], Option<usize>) -> bool,
    ) -> Option<(NodeId, usize, Option<usize>)> {
        if self.paint.has_active_retained_layers() { return self.top_help_with_presented(x, y, contains); }
        self.find_rev_in_grid(GridKind::Help, &self.hit.help_hits, x, y, |&(id, r, _, _)| (id, r), |_, &(id, r, seq, link)| {
            contains(id, r, link).then_some((id, seq, link))
        })
    }

    /// Walks `drop_hits` matching `(x, y)` in reverse paint order, returning the first `Some(T)`.
    #[inline]
    pub(in crate::runtime) fn find_drop_hit_at<T>(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4], usize) -> Option<T>) -> Option<T> {
        self.find_rev_in_grid(GridKind::Drops, &self.hit.drop_hits, x, y, |&(id, r, _)| (id, r), |_, &(id, r, seq)| f(id, r, seq))
    }

    /// Visits `drop_hits` candidates at `(x, y)` in reverse paint order.
    #[inline]
    fn for_each_drop_hit_rev_at(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4])) {
        let _ = self.find_drop_hit_at(x, y, |id, r, _| { f(id, r); None::<()> });
    }

    /// Topmost resolved hit or drop zone at `(x, y)`: whichever painted later wins.
    #[inline]
    pub(in crate::runtime) fn top_drop_or_hit_at(
        &self,
        x: f32,
        y: f32,
        mut resolve: impl FnMut(NodeId) -> Option<usize>,
    ) -> Option<usize> {
        let hit = self.find_hit_index_at(x, y, |k, id, r| {
            self.hit_contains(id, r, x, y).then(|| resolve(id)).flatten().map(|i| (k, i))
        });
        let zone = self.find_rev_in_grid(
            GridKind::Drops,
            &self.hit.drop_hits,
            x,
            y,
            |&(id, r, _)| (id, r),
            |drop_idx, &(id, r, seq)| {
                self.hit_contains(id, r, x, y)
                    .then(|| resolve(id))
                    .flatten()
                    .map(|i| (self.unified_drop_seq(seq, drop_idx), i))
            },
        );
        match (hit, zone) {
            (Some((k, h)), Some((seq, z))) => Some(if k >= seq { h } else { z }),
            (h, z) => h.or(z).map(|(_, i)| i),
        }
    }

    /// Every resolved hit and/or drop target at `(x, y)`, topmost first in paint order, with each
    /// node listed once even when it has multiple hit rects or appears in both lists.
    pub(in crate::runtime) fn collect_hits_at(
        &self,
        x: f32,
        y: f32,
        interactive: bool,
        drop_targets: bool,
        mut resolve: impl FnMut(NodeId) -> Option<usize>,
        out: &mut Vec<usize>,
    ) {
        let mut seen = HashSet::default();
        let mut push = |id: NodeId, r: [f32; 4]| {
            if self.hit_contains(id, r, x, y)
                && let Some(i) = resolve(id)
                && seen.insert(i)
            {
                out.push(i);
            }
        };
        match (interactive, drop_targets) {
            (true, false) => {
                self.for_each_hit_rev_at(x, y, |id, r| {
                    push(id, r);
                    ControlFlow::Continue(())
                });
            }
            (false, true) => {
                self.for_each_drop_hit_rev_at(x, y, push);
            }
            (true, true) => {
                if self.paint.has_active_retained_layers() { self.collect_hits_both_with_presented(x, y, resolve, out); return; }
                let use_h = self.should_use_grid(self.hit.hits.len(), x, y);
                let use_d = self.should_use_grid(self.hit.drop_hits.len(), x, y);
                if use_h {
                    self.ensure_grid(GridKind::Hits, &self.hit.hits, |&e| e);
                }
                if use_d {
                    self.ensure_grid(GridKind::Drops, &self.hit.drop_hits, |&(id, r, _)| (id, r));
                }
                let borrow = self.hit.grids.borrow();
                let mut hc = if use_h
                    && let Some(s) = borrow.as_deref().and_then(|g| g.hits.query_slices(x, y))
                {
                    RevCursor::Grid(s)
                } else {
                    RevCursor::Full(self.hit.hits.len())
                };
                let mut dc = if use_d
                    && let Some(s) = borrow.as_deref().and_then(|g| g.drops.query_slices(x, y))
                {
                    RevCursor::Grid(s)
                } else {
                    RevCursor::Full(self.hit.drop_hits.len())
                };
                let mut next_h = hc.next();
                let mut next_d = dc.next();
                while next_h.is_some() || next_d.is_some() {
                    let take_hit = match (next_h, next_d) {
                        (Some(hi), Some(di)) => hi >= self.hit.drop_hits[di].2,
                        (Some(_), None) => true,
                        (None, Some(_)) => false,
                        (None, None) => break,
                    };
                    if take_hit {
                        if let Some(hi) = next_h {
                            let (id, r) = self.hit.hits[hi];
                            push(id, r);
                        }
                        next_h = hc.next();
                    } else {
                        if let Some(di) = next_d {
                            let (id, r, _) = self.hit.drop_hits[di];
                            push(id, r);
                        }
                        next_d = dc.next();
                    }
                }
            }
            (false, false) => {}
        }
    }

    /// Whether `id` has a hit rect containing `(x, y)` this frame.
    #[inline]
    pub(in crate::runtime) fn node_in_hits_at(&self, id: NodeId, x: f32, y: f32) -> bool {
        self.find_hit_at(x, y, |hid, r| (hid == id && self.hit_contains(hid, r, x, y)).then_some(())).is_some()
    }

    /// Whether `id` has a drop-target hit rect containing `(x, y)` this frame.
    #[inline]
    pub(in crate::runtime) fn node_in_drop_hits_at(&self, id: NodeId, x: f32, y: f32) -> bool {
        self.find_drop_hit_at(x, y, |hid, r, _| (hid == id && self.hit_contains(hid, r, x, y)).then_some(())).is_some()
    }

    /// Whether `id` appears anywhere in the current frame's base `hit.hits` list, using a
    /// lazily cached `NodeId` set (`O(1)` lookup) once `hits.len() >= GRID_THRESHOLD`.
    #[inline]
    pub(in crate::runtime::input::hit) fn has_base_hit_id(&self, id: NodeId) -> bool {
        let slice = &self.hit.hits;
        if slice.len() < GRID_THRESHOLD {
            return slice.iter().any(|&(hid, _)| hid == id);
        }
        let stamp = (self.hit.grid_seq(), slice.len(), slice.as_ptr().cast());
        let needs_rebuild = self.hit.grids.borrow().as_deref()
            .is_none_or(|g| g.present_hits.stamp != Some(stamp));
        if needs_rebuild {
            let mut slot = self.hit.grids.borrow_mut();
            let grids = slot.get_or_insert_with(|| Box::new(HitGrids::default()));
            grids.present_hits.ids.clear();
            grids.present_hits.ids.extend(slice.iter().map(|&(hid, _)| hid));
            grids.present_hits.stamp = Some(stamp);
            #[cfg(test)]
            { grids.present_hits.rebuilds += 1; }
        }
        let borrow = self.hit.grids.borrow();
        borrow.as_deref().is_some_and(|g| g.present_hits.ids.contains(&id))
    }

    #[cfg(test)]
    pub(in crate::runtime::input) fn present_hits_rebuilds(&self) -> usize {
        self.hit.grids.borrow().as_deref().map_or(0, |g| g.present_hits.rebuilds)
    }

    /// Whether `id` has any hit rects this frame, and if so whether any contains `(x, y)`.
    #[inline]
    pub(in crate::runtime) fn has_node_hit_at(&self, id: NodeId, x: f32, y: f32) -> Option<bool> {
        if let Some(hit) = self.has_retained_node_hit_at(id, x, y) { return Some(hit); }
        if self.node_in_hits_at(id, x, y) {
            return Some(true);
        }
        self.has_base_hit_id(id).then_some(false)
    }
}
