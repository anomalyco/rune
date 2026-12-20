//! Spatial-node inverse-transform hit testing, coalesced per-list `spatial_id` runs, and lazy
//! content-local per-run [`SpatialGrid`] caches (`RUNE_SPATIAL_NODES`, default `1`; opt-out `0`).
//!
//! When `SpatialTree` is inactive (`nodes().is_empty()`), every helper exits on a single branch
//! with zero heap allocations. When active, non-zero `spatial_id` index runs are checked against
//! their flattened 4-hop `SpatialNode::clip` chain once per run, window points are inverse-mapped
//! to content-local coordinates once per run, and runs with at least [`GRID_THRESHOLD`] entries
//! cache a local [`SpatialGrid`] keyed by [`GridStamp`] (preserved across pure-scroll frames).

use std::mem::size_of;
use std::ops::Range;

use rune_paint::SpatialNode;

use super::grid::{
    GRID_THRESHOLD, GridKind, GridQuery, GridStamp, HitVisit, IndexPred, MAX_INDEXED_LEN, RectAt,
    SpatialGrid, find_rev_query_dyn, for_each_fwd_query_dyn,
};
use super::packed::HitEntry;
use super::*;

const OPEN_EDGE_PX: f32 = 1e6 - 1.0;

type SegmentPred<'a> = &'a mut dyn FnMut(usize, usize, u16) -> bool;
type SegmentVisit<'a> = &'a mut dyn FnMut(usize, usize, u16);
type PackedHitPred<'a> = &'a mut dyn FnMut(HitEntry, f32, f32) -> bool;

/// Coalesces a non-zero `spatial_id` range `start..end` onto `runs` (`0 B` when `sid == 0`).
#[inline]
#[doc(hidden)]
pub fn push_spatial_run(runs: &mut Vec<(Range<u32>, u16)>, start: usize, end: usize, sid: u16) {
    if sid == 0 || end <= start {
        return;
    }
    let (Ok(s), Ok(e)) = (u32::try_from(start), u32::try_from(end)) else {
        return;
    };
    if let Some(last) = runs.last_mut()
        && last.1 == sid
        && last.0.end == s
    {
        last.0.end = e;
        return;
    }
    runs.push((s..e, sid));
}

#[inline(always)]
fn safe_scale(scale: f32) -> f32 {
    if scale > 0.0 && scale.is_finite() {
        scale
    } else {
        1.0
    }
}

#[inline(always)]
fn spatial_offset_pt(nodes: &[SpatialNode], sid: u16, s: f32) -> [f32; 2] {
    match nodes.get(usize::from(sid)) {
        Some(sn) => [sn.offset[0] / s, sn.offset[1] / s],
        None => [0.0, 0.0],
    }
}

#[inline]
fn spatial_clip_pt(nodes: &[SpatialNode], sid: u16, s: f32) -> [f32; 4] {
    let mut clip = NO_CLIP;
    let mut cur = usize::from(sid);
    for _ in 0..5 {
        let Some(sn) = nodes.get(cur) else { break };
        clip = intersect(clip, sn.clip);
        let next = ((sn.meta >> 8) & 0xFF) as usize;
        if next == 0 || next == cur {
            break;
        }
        cur = next;
    }
    let conv = |v: f32, open: f32| if v.abs() >= OPEN_EDGE_PX { open } else { v / s };
    [
        conv(clip[0], NO_CLIP[0]),
        conv(clip[1], NO_CLIP[1]),
        conv(clip[2], NO_CLIP[2]),
        conv(clip[3], NO_CLIP[3]),
    ]
}

#[inline(always)]
fn shift_open_rect(r: [f32; 4], [dx, dy]: [f32; 2], s: f32) -> [f32; 4] {
    let open = 9e5 / s.max(1.0);
    let sh = |v: f32, d: f32| if v.abs() >= open { v } else { v + d };
    [sh(r[0], dx), sh(r[1], dy), sh(r[2], dx), sh(r[3], dy)]
}

#[inline(always)]
fn segment_key(start: usize, end: usize) -> u64 {
    ((start as u64) << 32) | (end as u32 as u64)
}

enum LocalGrid {
    Fallback,
    Empty,
    Active {
        origin: [f32; 2],
        max: [f32; 2],
        grid: SpatialGrid,
    },
}

enum LocalQuery<'a> {
    Empty,
    Fallback,
    Hit(GridQuery<'a>),
}

impl LocalGrid {
    #[inline(never)]
    fn build(len: usize, rect_of: RectAt<'_>) -> Self {
        let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
        let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        let mut any = false;
        for k in 0..len {
            let r = rect_of(k);
            if !(r[0] < r[2] && r[1] < r[3]) {
                continue;
            }
            if !r[0].is_finite() || !r[1].is_finite() || !r[2].is_finite() || !r[3].is_finite() {
                return Self::Fallback;
            }
            min_x = min_x.min(r[0]);
            min_y = min_y.min(r[1]);
            max_x = max_x.max(r[2]);
            max_y = max_y.max(r[3]);
            any = true;
        }
        if !any {
            return Self::Empty;
        }
        let (bw, bh) = ((max_x - min_x).next_up(), (max_y - min_y).next_up());
        if !(bw > 0.0 && bh > 0.0 && bw.is_finite() && bh.is_finite()) {
            return Self::Fallback;
        }
        let mut grid = SpatialGrid::default();
        grid.rebuild_raw_dyn(bw, bh, len, &mut |k| {
            let r = rect_of(k);
            [r[0] - min_x, r[1] - min_y, r[2] - min_x, r[3] - min_y]
        });
        Self::Active {
            origin: [min_x, min_y],
            max: [max_x, max_y],
            grid,
        }
    }

    #[inline]
    fn query_fast(&self, lx: f32, ly: f32) -> LocalQuery<'_> {
        match self {
            Self::Empty => LocalQuery::Empty,
            Self::Fallback => LocalQuery::Fallback,
            Self::Active { origin, max, grid } => {
                if lx < origin[0] || ly < origin[1] || lx >= max[0] || ly >= max[1] {
                    return LocalQuery::Empty;
                }
                match grid.query_fast(lx - origin[0], ly - origin[1]) {
                    Some(q) => LocalQuery::Hit(q),
                    None => LocalQuery::Fallback,
                }
            }
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        match self {
            Self::Active { grid, .. } => grid.retained_bytes(),
            Self::Fallback | Self::Empty => 0,
        }
    }
}

#[derive(Default)]
struct ChunkGridTable {
    stamp: Option<GridStamp>,
    entries: HashMap<u64, LocalGrid>,
    #[cfg(any(test, feature = "test-helpers"))]
    rebuilds: usize,
}

impl ChunkGridTable {
    #[inline]
    fn clear_if_stale(&mut self, stamp: GridStamp) {
        if self.stamp != Some(stamp) {
            self.entries.clear();
            self.stamp = Some(stamp);
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        let bucket_bytes = self
            .entries
            .capacity()
            .saturating_mul(size_of::<u64>() + size_of::<LocalGrid>() + 1);
        self.entries.values().fold(bucket_bytes, |acc, g| {
            acc.saturating_add(g.retained_bytes())
        })
    }
}

/// Lazy per-run content-local [`SpatialGrid`] tables keyed by [`GridStamp`], preserved across
/// pure-scroll frames and cleared only when the backing hit slice rebuilds.
#[derive(Default)]
#[doc(hidden)]
pub struct ChunkGrids {
    hits: ChunkGridTable,
    wheel: ChunkGridTable,
    help: ChunkGridTable,
    drops: ChunkGridTable,
}

impl ChunkGrids {
    #[inline]
    fn get(&self, kind: GridKind) -> &ChunkGridTable {
        match kind {
            GridKind::Hits => &self.hits,
            GridKind::Wheel => &self.wheel,
            GridKind::Help => &self.help,
            GridKind::Drops => &self.drops,
        }
    }

    #[inline]
    fn get_mut(&mut self, kind: GridKind) -> &mut ChunkGridTable {
        match kind {
            GridKind::Hits => &mut self.hits,
            GridKind::Wheel => &mut self.wheel,
            GridKind::Help => &mut self.help,
            GridKind::Drops => &mut self.drops,
        }
    }

    #[doc(hidden)]
    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.hits.retained_bytes())
            .saturating_add(self.wheel.retained_bytes())
            .saturating_add(self.help.retained_bytes())
            .saturating_add(self.drops.retained_bytes())
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn total_rebuilds(&self) -> usize {
        self.hits.rebuilds + self.wheel.rebuilds + self.help.rebuilds + self.drops.rebuilds
    }
}

#[inline(never)]
fn find_segment_rev(len: usize, runs: &[(Range<u32>, u16)], visit: SegmentPred<'_>) -> bool {
    let mut cur = len;
    for (r, sid) in runs.iter().rev() {
        let sid = *sid;
        let s = (r.start as usize).min(cur);
        let e = (r.end as usize).min(cur);
        if cur > e && visit(e, cur, 0) {
            return true;
        }
        if e > s && visit(s, e, sid) {
            return true;
        }
        cur = cur.min(s);
    }
    cur > 0 && visit(0, cur, 0)
}

#[inline(never)]
fn for_each_segment_fwd(len: usize, runs: &[(Range<u32>, u16)], visit: SegmentVisit<'_>) {
    let mut cur = 0usize;
    for (r, sid) in runs {
        let sid = *sid;
        let s = (r.start as usize).min(len);
        let e = (r.end as usize).min(len);
        if s > cur {
            visit(cur, s, 0);
        }
        if e > s {
            visit(s, e, sid);
        }
        cur = cur.max(e);
    }
    if cur < len {
        visit(cur, len, 0);
    }
}

impl RuntimeCore {
    #[inline]
    pub(super) fn spatial_runs_for(&self, kind: GridKind) -> &[(Range<u32>, u16)] {
        match kind {
            GridKind::Hits => &self.hit.spatial_runs,
            GridKind::Wheel => &self.hit.wheel_spatial_runs,
            GridKind::Help => &self.hit.help_spatial_runs,
            GridKind::Drops => &self.hit.drop_spatial_runs,
        }
    }

    #[inline(always)]
    fn resolved_sid_of(&self, i: usize) -> u16 {
        let sid = self.paint.spatial.cur_sid_of(i);
        if sid != 0 || self.paint.seen().get(i).copied().unwrap_or(true) {
            return sid;
        }
        self.fallback_spatial_sid(i)
    }

    /// Recovers the innermost enclosing `SpatialTree::entries` scope for an offscreen node whose
    /// `cur_node_sid` stayed `0` after `try_skip_offscreen_subtree` populated `paint.drawn[i]` in
    /// content-local coordinates.
    #[cold]
    #[inline(never)]
    fn fallback_spatial_sid(&self, i: usize) -> u16 {
        let entries = &self.paint.spatial.entries;
        if entries.len() <= 1
            || !(self.paint.spatial.frame_enabled || (self.tree.built && self.tree.built_matches()))
            || self.paint.drawn.len() != self.tree.nodes.len()
        {
            return 0;
        }
        let Some(node) = self.tree.get_node(i) else {
            return 0;
        };
        if node.hidden()
            || node.above.is_some()
            || node.vis_flags.raise()
            || self
                .paint
                .inh_scratch
                .get(i)
                .is_some_and(|h| h.anchor_hidden())
            || self.scene.presented(node.id).is_none()
        {
            return 0;
        }
        let mut cur = node.parent();
        while let Some(p) = cur {
            let pn = self.tree.node(p);
            for (sid, e) in entries.iter().enumerate().skip(1).rev() {
                if e.node_idx == p && e.node_id == pn.id {
                    return sid as u16;
                }
            }
            if pn.above.is_some() || pn.vis_flags.raise() {
                break;
            }
            cur = pn.parent();
        }
        0
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn spatial_offset_edges(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        if !self.paint.spatial.is_active() {
            return r;
        }
        let sid = self.resolved_sid_of(i);
        if sid == 0 {
            return r;
        }
        let [dx, dy] = self.paint.spatial.exact_offset_pt(sid);
        [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn spatial_offset_xywh(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        if !self.paint.spatial.is_active() {
            return r;
        }
        let sid = self.resolved_sid_of(i);
        if sid == 0 {
            return r;
        }
        let [dx, dy] = self.paint.spatial.exact_offset_pt(sid);
        [r[0] + dx, r[1] + dy, r[2], r[3]]
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn spatial_offset_point(&self, i: usize, x0: f32, y0: f32) -> [f32; 2] {
        if !self.paint.spatial.is_active() {
            return [x0, y0];
        }
        let sid = self.resolved_sid_of(i);
        if sid == 0 {
            return [x0, y0];
        }
        let [dx, dy] = self.paint.spatial.exact_offset_pt(sid);
        [x0 + dx, y0 + dy]
    }

    #[inline]
    pub(super) fn spatial_clip_for_node(
        &self,
        i: usize,
        clip_pt: [f32; 4],
        include_self: bool,
    ) -> [f32; 4] {
        let nodes = self.paint.spatial.nodes();
        if nodes.is_empty() {
            return clip_pt;
        }
        let sid = self.resolved_sid_of(i);
        let clip_sid = if include_self {
            let owned = self.paint.spatial.scroll_scope_owned_by(i);
            if owned != 0 { owned } else { sid }
        } else {
            sid
        };
        if sid == 0 && clip_sid == 0 {
            return clip_pt;
        }
        let s = safe_scale(self.env.scale);
        let shift_sid = if !include_self && sid != 0 {
            self.paint
                .spatial
                .pre_open_owner_parent(sid, i)
                .unwrap_or(sid)
        } else if include_self && clip_sid != sid {
            clip_sid
        } else {
            sid
        };
        let shifted = if shift_sid != 0 {
            shift_open_rect(clip_pt, spatial_offset_pt(nodes, shift_sid, s), s)
        } else {
            clip_pt
        };
        if clip_sid != 0 {
            intersect(shifted, spatial_clip_pt(nodes, clip_sid, s))
        } else {
            shifted
        }
    }

    #[inline]
    pub(super) fn spatial_local_point(&self, sid: u16, x: f32, y: f32) -> Option<(f32, f32)> {
        let nodes = self.paint.spatial.nodes();
        let sn = nodes.get(usize::from(sid))?;
        let s = safe_scale(self.env.scale);
        if !contains(spatial_clip_pt(nodes, sid, s), x, y) {
            return None;
        }
        Some((x - sn.offset[0] / s, y - sn.offset[1] / s))
    }

    #[inline]
    pub(super) fn spatial_rect_to_window(&self, i: usize, r: [f32; 4]) -> Option<[f32; 4]> {
        let nodes = self.paint.spatial.nodes();
        if nodes.is_empty() {
            return None;
        }
        let sid = self.resolved_sid_of(i);
        if sid == 0 {
            return None;
        }
        let s = safe_scale(self.env.scale);
        let [dx, dy] = spatial_offset_pt(nodes, sid, s);
        Some(intersect(
            [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy],
            spatial_clip_pt(nodes, sid, s),
        ))
    }

    #[inline]
    pub(super) fn spatial_hit_contains(
        &self,
        id: NodeId,
        r: [f32; 4],
        x: f32,
        y: f32,
    ) -> Option<bool> {
        if !self.paint.spatial.is_active() {
            return None;
        }
        let &i = self.tree.node_index.get(&id)?;
        let sid = self.resolved_sid_of(i);
        if sid == 0 {
            return None;
        }
        let Some((lx, ly)) = self.spatial_local_point(sid, x, y) else {
            return Some(false);
        };
        Some(contains(r, lx, ly) && self.slant_contains_local_node(i, lx, ly))
    }

    #[inline]
    fn ensure_chunk_grid(
        &self,
        kind: GridKind,
        stamp: GridStamp,
        key: u64,
        len: usize,
        rect_of: RectAt<'_>,
    ) {
        {
            let b = self.hit.chunk_grids.borrow();
            if let Some(cg) = b.as_deref() {
                let table = cg.get(kind);
                if table.stamp == Some(stamp) && table.entries.contains_key(&key) {
                    return;
                }
            }
        }
        self.rebuild_chunk_grid(kind, stamp, key, len, rect_of);
    }

    #[cold]
    #[inline(never)]
    fn rebuild_chunk_grid(
        &self,
        kind: GridKind,
        stamp: GridStamp,
        key: u64,
        len: usize,
        rect_of: RectAt<'_>,
    ) {
        let mut slot = self.hit.chunk_grids.borrow_mut();
        let cg = slot.get_or_insert_with(|| Box::new(ChunkGrids::default()));
        let table = cg.get_mut(kind);
        table.clear_if_stale(stamp);
        table.entries.insert(key, LocalGrid::build(len, rect_of));
        #[cfg(any(test, feature = "test-helpers"))]
        {
            table.rebuilds = table.rebuilds.saturating_add(1);
        }
    }

    /// Reverse painter-order query over packed `HitEntry`s when `spatial_runs` is non-empty.
    /// Checks each spatial run's flattened clip chain once and passes entry-local `(qx, qy)` to `f`.
    #[inline]
    pub(super) fn find_packed_hit_spatial_at<T>(
        &self,
        entries: &[HitEntry],
        x: f32,
        y: f32,
        mut f: impl FnMut(HitEntry, f32, f32) -> Option<T>,
    ) -> Option<T> {
        let mut out = None;
        self.find_packed_hit_spatial_at_dyn(entries, [x, y], &mut |entry, qx, qy| {
            out = f(entry, qx, qy);
            out.is_some()
        });
        out
    }

    #[cold]
    #[inline(never)]
    fn find_packed_hit_spatial_at_dyn(
        &self,
        entries: &[HitEntry],
        point: [f32; 2],
        visit: PackedHitPred<'_>,
    ) {
        let [x, y] = point;
        let len = entries.len();
        let stamp = self.grid_stamp(&self.hit.hits);
        let no_turns = self.paint.turn_scratch.is_empty();
        find_segment_rev(len, &self.hit.spatial_runs, &mut |start, end, sid| {
            let (qx, qy) = if sid != 0 {
                let Some(local) = self.spatial_local_point(sid, x, y) else {
                    return false;
                };
                local
            } else {
                (x, y)
            };
            let seg_len = end - start;
            if seg_len >= GRID_THRESHOLD && seg_len <= MAX_INDEXED_LEN && (sid != 0 || no_turns) {
                let key = segment_key(start, end);
                self.ensure_chunk_grid(GridKind::Hits, stamp, key, seg_len, &mut |k| {
                    entries[start + k].rect
                });
                let borrow = self.hit.chunk_grids.borrow();
                if let Some(lg) = borrow.as_deref().and_then(|c| c.hits.entries.get(&key)) {
                    match lg.query_fast(qx, qy) {
                        LocalQuery::Empty => return false,
                        LocalQuery::Hit(q) => {
                            return find_rev_query_dyn(q, &mut |k| visit(entries[start + k], qx, qy));
                        }
                        LocalQuery::Fallback => {}
                    }
                }
            }
            (start..end).rev().any(|idx| visit(entries[idx], qx, qy))
        });
    }

    /// Reverse painter-order query over `slice` when its `spatial_runs` list is non-empty.
    #[inline]
    pub(super) fn find_spatial_rev_in_grid<E, T>(
        &self,
        kind: GridKind,
        slice: &[E],
        x: f32,
        y: f32,
        mut entry_of: impl FnMut(&E) -> (NodeId, [f32; 4]),
        mut f: impl FnMut(usize, &E) -> Option<T>,
    ) -> Option<T> {
        let mut out = None;
        self.find_spatial_rev_in_grid_dyn(
            kind,
            self.grid_stamp(slice),
            [x, y],
            &mut |idx| entry_of(&slice[idx]).1,
            &mut |idx| {
                out = f(idx, &slice[idx]);
                out.is_some()
            },
        );
        out
    }

    #[cold]
    #[inline(never)]
    fn find_spatial_rev_in_grid_dyn(
        &self,
        kind: GridKind,
        stamp: GridStamp,
        point: [f32; 2],
        rect_of: RectAt<'_>,
        visit: IndexPred<'_>,
    ) {
        let [x, y] = point;
        let len = stamp.len;
        let no_turns = self.paint.turn_scratch.is_empty();
        let runs = self.spatial_runs_for(kind);
        find_segment_rev(len, runs, &mut |start, end, sid| {
            let (qx, qy) = if sid != 0 {
                let Some(local) = self.spatial_local_point(sid, x, y) else {
                    return false;
                };
                local
            } else {
                (x, y)
            };
            let filter_local = sid != 0 || no_turns;
            let seg_len = end - start;
            if seg_len >= GRID_THRESHOLD && seg_len <= MAX_INDEXED_LEN && filter_local {
                let key = segment_key(start, end);
                self.ensure_chunk_grid(kind, stamp, key, seg_len, &mut |k| rect_of(start + k));
                let borrow = self.hit.chunk_grids.borrow();
                if let Some(lg) = borrow
                    .as_deref()
                    .and_then(|c| c.get(kind).entries.get(&key))
                {
                    match lg.query_fast(qx, qy) {
                        LocalQuery::Empty => return false,
                        LocalQuery::Hit(q) => {
                            return find_rev_query_dyn(q, &mut |k| {
                                let idx = start + k;
                                contains(rect_of(idx), qx, qy) && visit(idx)
                            });
                        }
                        LocalQuery::Fallback => {}
                    }
                }
            }
            (start..end)
                .rev()
                .any(|idx| (!filter_local || contains(rect_of(idx), qx, qy)) && visit(idx))
        });
    }

    /// Ascending painter-order visit over `self.hit.hits` when `spatial_runs` is non-empty.
    #[inline]
    pub(super) fn for_each_base_hit_spatial_at(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(NodeId, [f32; 4]),
    ) {
        self.for_each_base_hit_spatial_at_dyn(x, y, &mut f);
    }

    #[cold]
    #[inline(never)]
    fn for_each_base_hit_spatial_at_dyn(&self, x: f32, y: f32, visit: HitVisit<'_>) {
        let slice = &self.hit.hits;
        let len = slice.len();
        let stamp = self.grid_stamp(slice);
        let no_turns = self.paint.turn_scratch.is_empty();
        for_each_segment_fwd(len, &self.hit.spatial_runs, &mut |start, end, sid| {
            let (qx, qy) = if sid != 0 {
                let Some(p) = self.spatial_local_point(sid, x, y) else {
                    return;
                };
                p
            } else {
                (x, y)
            };
            let filter_local = sid != 0 || no_turns;
            let seg_len = end - start;
            if seg_len >= GRID_THRESHOLD && seg_len <= MAX_INDEXED_LEN && filter_local {
                let key = segment_key(start, end);
                self.ensure_chunk_grid(GridKind::Hits, stamp, key, seg_len, &mut |k| {
                    slice[start + k].1
                });
                let borrow = self.hit.chunk_grids.borrow();
                if let Some(lg) = borrow.as_deref().and_then(|c| c.hits.entries.get(&key)) {
                    match lg.query_fast(qx, qy) {
                        LocalQuery::Empty => return,
                        LocalQuery::Hit(q) => {
                            for_each_fwd_query_dyn(q, &mut |k| {
                                let (id, r) = slice[start + k];
                                if contains(r, qx, qy) {
                                    visit(id, r);
                                }
                            });
                            return;
                        }
                        LocalQuery::Fallback => {}
                    }
                }
            }
            for &(id, r) in &slice[start..end] {
                if !filter_local || contains(r, qx, qy) {
                    visit(id, r);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit_rect(r: [f32; 4], x: f32, y: f32) -> bool {
        x >= r[0] && y >= r[1] && x < r[2] && y < r[3]
    }

    #[test]
    fn segment_walkers_reverse_forward_parity_and_early_exit() {
        let mut seen = Vec::new();
        assert!(!find_segment_rev(0, &[], &mut |s, e, sid| {
            seen.push((s, e, sid));
            false
        }));
        for_each_segment_fwd(0, &[], &mut |s, e, sid| seen.push((s, e, sid)));
        assert!(seen.is_empty());

        let runs = &[(2..5, 1), (5..7, 2), (9..10, 3)];
        let mut fwd = Vec::new();
        for_each_segment_fwd(12, runs, &mut |s, e, sid| fwd.push((s, e, sid)));
        assert_eq!(fwd, [(0, 2, 0), (2, 5, 1), (5, 7, 2), (7, 9, 0), (9, 10, 3), (10, 12, 0)]);

        let mut rev = Vec::new();
        assert!(!find_segment_rev(12, runs, &mut |s, e, sid| {
            rev.push((s, e, sid));
            false
        }));
        let mut rev_flipped = rev.clone();
        rev_flipped.reverse();
        assert_eq!(rev_flipped, fwd);

        let mut stopped = Vec::new();
        assert!(find_segment_rev(12, runs, &mut |s, e, sid| {
            stopped.push((s, e, sid));
            sid == 2
        }));
        assert_eq!(stopped, [(10, 12, 0), (9, 10, 3), (7, 9, 0), (5, 7, 2)]);

        stopped.clear();
        assert!(find_segment_rev(12, runs, &mut |s, e, sid| {
            stopped.push((s, e, sid));
            s == 10
        }));
        assert_eq!(stopped, [(10, 12, 0)]);

        stopped.clear();
        assert!(find_segment_rev(12, runs, &mut |s, e, sid| {
            stopped.push((s, e, sid));
            s == 0
        }));
        assert_eq!(stopped, rev);
    }

    #[test]
    fn local_grid_empty_fallback_and_shifted_parity() {
        let empty = LocalGrid::build(0, &mut |_| [0.0; 4]);
        assert!(matches!(empty.query_fast(0.0, 0.0), LocalQuery::Empty));

        let degen = LocalGrid::build(2, &mut |_| [5.0, 5.0, 5.0, 10.0]);
        assert!(matches!(degen.query_fast(5.0, 6.0), LocalQuery::Empty));

        let non_finite = LocalGrid::build(1, &mut |_| [0.0, 0.0, f32::INFINITY, 10.0]);
        assert!(matches!(non_finite.query_fast(1.0, 1.0), LocalQuery::Fallback));

        let rects: Vec<[f32; 4]> = (0..GRID_THRESHOLD)
            .map(|i| [-100.0 + (i as f32) * 2.0, -50.0, -80.0 + (i as f32) * 2.0, -30.0])
            .collect();
        let lg = LocalGrid::build(rects.len(), &mut |i| rects[i]);
        assert!(matches!(lg.query_fast(-101.0, -40.0), LocalQuery::Empty));

        let (qx, qy) = (-95.0, -40.0);
        let want_fwd: Vec<usize> = (0..rects.len()).filter(|&i| hit_rect(rects[i], qx, qy)).collect();
        let want_rev: Vec<usize> = want_fwd.iter().copied().rev().collect();
        let mut got_rev = Vec::new();
        let mut got_fwd = Vec::new();
        match lg.query_fast(qx, qy) {
            LocalQuery::Hit(q) => {
                find_rev_query_dyn(q, &mut |k| {
                    if hit_rect(rects[k], qx, qy) {
                        got_rev.push(k);
                    }
                    false
                });
            }
            _ => panic!("expected active LocalGrid hit"),
        }
        match lg.query_fast(qx, qy) {
            LocalQuery::Hit(q) => {
                for_each_fwd_query_dyn(q, &mut |k| {
                    if hit_rect(rects[k], qx, qy) {
                        got_fwd.push(k);
                    }
                });
            }
            _ => panic!("expected active LocalGrid hit"),
        }
        assert_eq!(got_rev, want_rev);
        assert_eq!(got_fwd, want_fwd);
    }
}
