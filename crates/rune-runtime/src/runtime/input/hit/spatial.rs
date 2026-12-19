//! Spatial-node inverse-transform hit testing, coalesced per-list `spatial_id` runs, and lazy
//! content-local per-run [`SpatialGrid`] caches (`RUNE_SPATIAL_NODES=1`, default `0`).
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
    FwdCursor, GRID_THRESHOLD, GridKind, GridQuery, GridStamp, MAX_INDEXED_LEN, SpatialGrid,
    find_rev_query,
};
use super::packed::HitEntry;
use super::*;

const OPEN_EDGE_PX: f32 = 1e6 - 1.0;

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
    fn build(len: usize, mut rect_of: impl FnMut(usize) -> [f32; 4]) -> Self {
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
        grid.rebuild_raw(bw, bh, len, |k| {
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

#[inline]
fn find_segment_rev<T>(
    len: usize,
    runs: &[(Range<u32>, u16)],
    mut f: impl FnMut(usize, usize, u16) -> Option<T>,
) -> Option<T> {
    let mut cur = len;
    for (r, sid) in runs.iter().rev() {
        let sid = *sid;
        let s = (r.start as usize).min(cur);
        let e = (r.end as usize).min(cur);
        if cur > e
            && let Some(out) = f(e, cur, 0)
        {
            return Some(out);
        }
        if e > s
            && let Some(out) = f(s, e, sid)
        {
            return Some(out);
        }
        cur = cur.min(s);
    }
    if cur > 0 { f(0, cur, 0) } else { None }
}

#[inline]
fn for_each_segment_fwd(
    len: usize,
    runs: &[(Range<u32>, u16)],
    mut f: impl FnMut(usize, usize, u16),
) {
    let mut cur = 0usize;
    for (r, sid) in runs {
        let sid = *sid;
        let s = (r.start as usize).min(len);
        let e = (r.end as usize).min(len);
        if s > cur {
            f(cur, s, 0);
        }
        if e > s {
            f(s, e, sid);
        }
        cur = cur.max(e);
    }
    if cur < len {
        f(cur, len, 0);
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
            if pn.above.is_some() {
                break;
            }
            cur = pn.parent();
        }
        0
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn spatial_offset_edges(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        let nodes = self.paint.spatial.nodes();
        if nodes.is_empty() {
            return r;
        }
        let sid = self.resolved_sid_of(i);
        if sid == 0 {
            return r;
        }
        let [dx, dy] = spatial_offset_pt(nodes, sid, safe_scale(self.env.scale));
        [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn spatial_offset_xywh(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        let nodes = self.paint.spatial.nodes();
        if nodes.is_empty() {
            return r;
        }
        let sid = self.resolved_sid_of(i);
        if sid == 0 {
            return r;
        }
        let [dx, dy] = spatial_offset_pt(nodes, sid, safe_scale(self.env.scale));
        [r[0] + dx, r[1] + dy, r[2], r[3]]
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn spatial_offset_point(&self, i: usize, x0: f32, y0: f32) -> [f32; 2] {
        let nodes = self.paint.spatial.nodes();
        if nodes.is_empty() {
            return [x0, y0];
        }
        let sid = self.resolved_sid_of(i);
        if sid == 0 {
            return [x0, y0];
        }
        let [dx, dy] = spatial_offset_pt(nodes, sid, safe_scale(self.env.scale));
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
                .sticky_owner_parent(sid, i)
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
        rect_of: impl FnMut(usize) -> [f32; 4],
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
        rect_of: impl FnMut(usize) -> [f32; 4],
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
    #[cold]
    #[inline(never)]
    pub(super) fn find_packed_hit_spatial_at<T>(
        &self,
        entries: &[HitEntry],
        x: f32,
        y: f32,
        mut f: impl FnMut(HitEntry, f32, f32) -> Option<T>,
    ) -> Option<T> {
        let len = entries.len();
        let stamp = self.grid_stamp(&self.hit.hits);
        let no_turns = self.paint.turn_scratch.is_empty();
        find_segment_rev(len, &self.hit.spatial_runs, |start, end, sid| {
            let (qx, qy) = if sid != 0 {
                self.spatial_local_point(sid, x, y)?
            } else {
                (x, y)
            };
            let seg_len = end - start;
            if seg_len >= GRID_THRESHOLD && seg_len <= MAX_INDEXED_LEN && (sid != 0 || no_turns) {
                let key = segment_key(start, end);
                self.ensure_chunk_grid(GridKind::Hits, stamp, key, seg_len, |k| {
                    entries[start + k].rect
                });
                let borrow = self.hit.chunk_grids.borrow();
                if let Some(lg) = borrow.as_deref().and_then(|c| c.hits.entries.get(&key)) {
                    match lg.query_fast(qx, qy) {
                        LocalQuery::Empty => return None,
                        LocalQuery::Hit(q) => {
                            return find_rev_query(q, |k| f(entries[start + k], qx, qy));
                        }
                        LocalQuery::Fallback => {}
                    }
                }
            }
            (start..end).rev().find_map(|idx| f(entries[idx], qx, qy))
        })
    }

    /// Reverse painter-order query over `slice` when its `spatial_runs` list is non-empty.
    #[cold]
    #[inline(never)]
    pub(super) fn find_spatial_rev_in_grid<E, T>(
        &self,
        kind: GridKind,
        slice: &[E],
        x: f32,
        y: f32,
        mut entry_of: impl FnMut(&E) -> (NodeId, [f32; 4]),
        mut f: impl FnMut(usize, &E) -> Option<T>,
    ) -> Option<T> {
        let len = slice.len();
        let stamp = self.grid_stamp(slice);
        let no_turns = self.paint.turn_scratch.is_empty();
        let runs = self.spatial_runs_for(kind);
        find_segment_rev(len, runs, |start, end, sid| {
            let (qx, qy) = if sid != 0 {
                self.spatial_local_point(sid, x, y)?
            } else {
                (x, y)
            };
            let filter_local = sid != 0 || no_turns;
            let seg_len = end - start;
            if seg_len >= GRID_THRESHOLD && seg_len <= MAX_INDEXED_LEN && filter_local {
                let key = segment_key(start, end);
                self.ensure_chunk_grid(kind, stamp, key, seg_len, |k| {
                    entry_of(&slice[start + k]).1
                });
                let borrow = self.hit.chunk_grids.borrow();
                if let Some(lg) = borrow
                    .as_deref()
                    .and_then(|c| c.get(kind).entries.get(&key))
                {
                    match lg.query_fast(qx, qy) {
                        LocalQuery::Empty => return None,
                        LocalQuery::Hit(q) => {
                            return find_rev_query(q, |k| {
                                let idx = start + k;
                                if contains(entry_of(&slice[idx]).1, qx, qy) {
                                    f(idx, &slice[idx])
                                } else {
                                    None
                                }
                            });
                        }
                        LocalQuery::Fallback => {}
                    }
                }
            }
            (start..end).rev().find_map(|idx| {
                if !filter_local || contains(entry_of(&slice[idx]).1, qx, qy) {
                    f(idx, &slice[idx])
                } else {
                    None
                }
            })
        })
    }

    /// Ascending painter-order visit over `self.hit.hits` when `spatial_runs` is non-empty.
    #[cold]
    #[inline(never)]
    pub(super) fn for_each_base_hit_spatial_at(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(NodeId, [f32; 4]),
    ) {
        let slice = &self.hit.hits;
        let len = slice.len();
        let stamp = self.grid_stamp(slice);
        let no_turns = self.paint.turn_scratch.is_empty();
        for_each_segment_fwd(len, &self.hit.spatial_runs, |start, end, sid| {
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
                self.ensure_chunk_grid(GridKind::Hits, stamp, key, seg_len, |k| slice[start + k].1);
                let borrow = self.hit.chunk_grids.borrow();
                if let Some(lg) = borrow.as_deref().and_then(|c| c.hits.entries.get(&key)) {
                    match lg.query_fast(qx, qy) {
                        LocalQuery::Empty => return,
                        LocalQuery::Hit(GridQuery::Single(indices)) => {
                            for &k in indices {
                                let (id, r) = slice[start + k as usize];
                                if contains(r, qx, qy) {
                                    f(id, r);
                                }
                            }
                            return;
                        }
                        LocalQuery::Hit(GridQuery::Multi(slices)) => {
                            let mut cur = FwdCursor::Grid(slices);
                            while let Some(k) = cur.next() {
                                let (id, r) = slice[start + k];
                                if contains(r, qx, qy) {
                                    f(id, r);
                                }
                            }
                            return;
                        }
                        LocalQuery::Fallback => {}
                    }
                }
            }
            for &(id, r) in &slice[start..end] {
                if !filter_local || contains(r, qx, qy) {
                    f(id, r);
                }
            }
        });
    }
}
