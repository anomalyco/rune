use std::ops::ControlFlow;

use super::*;

type EntryAt<'a> = &'a mut dyn FnMut(usize) -> (NodeId, [f32; 4]);
type BaseHitIndexPred<'a> = &'a mut dyn FnMut(usize, NodeId, [f32; 4]) -> bool;
type HitPred<'a> = &'a mut dyn FnMut(NodeId, [f32; 4]) -> bool;
type HelpPred<'a> = &'a mut dyn FnMut(NodeId, [f32; 4], Option<usize>) -> bool;
type DropHitPred<'a> = &'a mut dyn FnMut(NodeId, [f32; 4], usize) -> bool;
type NodeResolve<'a> = &'a mut dyn FnMut(NodeId) -> Option<usize>;

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn should_use_grid(&self, len: usize, x: f32, y: f32) -> bool {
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
    #[doc(hidden)] pub fn grid_stamp<T>(&self, slice: &[T]) -> GridStamp {
        self.grid_stamp_raw(slice.len(), slice.as_ptr().cast())
    }

    #[inline]
    fn grid_stamp_raw(&self, len: usize, ptr: *const ()) -> GridStamp {
        GridStamp {
            seq: self.hit.grid_seq(),
            len,
            ptr,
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

    #[inline]
    #[doc(hidden)] pub fn rebuild_grid<T>(
        &self,
        kind: GridKind,
        stamp: GridStamp,
        slice: &[T],
        mut entry_of: impl FnMut(&T) -> (NodeId, [f32; 4]),
    ) {
        self.rebuild_grid_dyn(kind, stamp, slice.len(), &mut |idx| entry_of(&slice[idx]));
    }

    #[cold]
    #[inline(never)]
    fn rebuild_grid_dyn(&self, kind: GridKind, stamp: GridStamp, len: usize, entry_of: EntryAt<'_>) {
        let (vw, vh) = self.viewport;
        let turned = !self.paint.turn_scratch.is_empty();
        let mut slot = self.hit.grids.borrow_mut();
        let grids = slot.get_or_insert_with(|| Box::new(HitGrids::default()));
        let grid = grids.get_mut(kind);
        if !turned {
            grid.rebuild_dyn(stamp, vw, vh, len, &mut |idx| entry_of(idx).1);
        } else {
            grid.rebuild_dyn(stamp, vw, vh, len, &mut |idx| {
                let (id, r) = entry_of(idx);
                self.conservative_hit_rect(id, r)
            });
        }
    }

    #[inline]
    #[doc(hidden)] pub fn ensure_grid<T>(&self, kind: GridKind, slice: &[T], mut entry_of: impl FnMut(&T) -> (NodeId, [f32; 4])) {
        self.ensure_grid_dyn(kind, self.grid_stamp(slice), slice.len(), &mut |idx| entry_of(&slice[idx]));
    }

    #[inline(never)]
    fn ensure_grid_dyn(&self, kind: GridKind, stamp: GridStamp, len: usize, entry_of: EntryAt<'_>) {
        let fresh = self.hit.grids.borrow().as_deref().is_some_and(|g| g.get(kind).is_fresh(stamp));
        if fresh {
            return;
        }
        self.rebuild_grid_dyn(kind, stamp, len, entry_of);
    }

    /// Shared reverse-order query helper over `slice` backed by `SpatialGrid` when above threshold.
    #[inline]
    fn find_rev_in_grid<E>(
        &self,
        kind: GridKind,
        slice: &[E],
        x: f32,
        y: f32,
        mut entry_of: impl FnMut(&E) -> (NodeId, [f32; 4]),
        mut visit: impl FnMut(usize, &E) -> bool,
    ) -> bool {
        if !self.spatial_runs_for(kind).is_empty() && self.paint.spatial.is_active() {
            return self
                .find_spatial_rev_in_grid(kind, slice, x, y, entry_of, |idx, e| {
                    visit(idx, e).then_some(())
                })
                .is_some();
        }
        self.find_rev_in_grid_dyn(
            kind,
            self.grid_stamp(slice),
            [x, y],
            &mut |idx| entry_of(&slice[idx]),
            &mut |idx| visit(idx, &slice[idx]),
        )
    }

    #[inline(never)]
    fn find_rev_in_grid_dyn(
        &self,
        kind: GridKind,
        stamp: GridStamp,
        point: [f32; 2],
        entry_of: EntryAt<'_>,
        visit: IndexPred<'_>,
    ) -> bool {
        let [x, y] = point;
        let len = stamp.len;
        if !self.should_use_grid(len, x, y) {
            return (0..len).rev().any(visit);
        }
        let borrow = {
            let b = self.hit.grids.borrow();
            if b.as_deref().is_some_and(|g| g.get(kind).is_fresh(stamp)) {
                b
            } else {
                drop(b);
                self.rebuild_grid_dyn(kind, stamp, len, entry_of);
                self.hit.grids.borrow()
            }
        };
        let Some(query) = borrow.as_deref().and_then(|g| g.get(kind).query_fast(x, y)) else {
            drop(borrow);
            return (0..len).rev().any(visit);
        };
        find_rev_query_dyn(query, visit)
    }

    #[inline]
    #[doc(hidden)] pub fn find_base_hit_index_at<T>(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        let mut out = None;
        self.find_base_hit_index_at_dyn(x, y, &mut |k, id, r| {
            out = f(k, id, r);
            out.is_some()
        });
        out
    }

    #[inline(never)]
    fn find_base_hit_index_at_dyn(&self, x: f32, y: f32, visit: BaseHitIndexPred<'_>) -> bool {
        self.find_rev_in_grid(
            GridKind::Hits,
            &self.hit.hits,
            x,
            y,
            |&e| e,
            |k, &(id, r)| visit(k, id, r),
        )
    }

    #[inline]
    #[doc(hidden)] pub fn for_each_base_hit_at(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4])) {
        self.for_each_base_hit_at_dyn(x, y, &mut f);
    }

    #[inline(never)]
    fn for_each_base_hit_at_dyn(&self, x: f32, y: f32, visit: HitVisit<'_>) {
        if !self.hit.spatial_runs.is_empty() && self.paint.spatial.is_active() {
            self.for_each_base_hit_spatial_at(x, y, visit);
            return;
        }
        let slice = &self.hit.hits;
        if !self.should_use_grid(slice.len(), x, y) {
            for &(id, r) in slice { visit(id, r); }
            return;
        }
        let stamp = self.grid_stamp(slice);
        let borrow = {
            let b = self.hit.grids.borrow();
            if b.as_deref().is_some_and(|g| g.hits.is_fresh(stamp)) {
                b
            } else {
                drop(b);
                self.rebuild_grid_dyn(GridKind::Hits, stamp, slice.len(), &mut |idx| slice[idx]);
                self.hit.grids.borrow()
            }
        };
        let Some(query) = borrow.as_deref().and_then(|g| g.hits.query_fast(x, y)) else {
            drop(borrow);
            for &(id, r) in slice { visit(id, r); }
            return;
        };
        for_each_fwd_query_dyn(query, &mut |idx| {
            let (id, r) = slice[idx];
            visit(id, r);
        });
    }

    /// Walks `hits` matching `(x, y)` in reverse paint order, returning the first `Some(T)`.
    #[inline]
    #[doc(hidden)] pub fn find_hit_at<T>(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        let mut out = None;
        self.find_hit_index_at_dyn(x, y, &mut |_, id, r| {
            out = f(id, r);
            out.is_some()
        });
        out
    }

    /// Walks `hits` matching `(x, y)` in reverse paint order with each entry's index.
    #[inline]
    #[doc(hidden)] pub fn find_hit_index_at<T>(&self, x: f32, y: f32, mut f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        let mut out = None;
        self.find_hit_index_at_dyn(x, y, &mut |k, id, r| {
            out = f(k, id, r);
            out.is_some()
        });
        out
    }

    #[inline(never)]
    fn find_hit_index_at_dyn(&self, x: f32, y: f32, visit: BaseHitIndexPred<'_>) -> bool {
        if self.paint.has_active_retained_layers() {
            return self
                .find_hit_with_presented(x, y, |k, id, r| visit(k, id, r).then_some(()))
                .is_some();
        }
        self.find_base_hit_index_at_dyn(x, y, visit)
    }

    /// Topmost hit `NodeId` containing `(x, y)`.
    #[inline]
    #[doc(hidden)] pub fn top_hit_id_at(&self, x: f32, y: f32) -> Option<NodeId> {
        self.find_hit_at(x, y, |id, r| self.hit_contains(id, r, x, y).then_some(id))
    }

    /// Index and `NodeId` of the topmost hit containing `(x, y)`.
    #[inline]
    #[doc(hidden)] pub fn top_hit_index_at(&self, x: f32, y: f32) -> Option<(usize, NodeId)> {
        self.find_hit_index_at(x, y, |k, id, r| self.hit_contains(id, r, x, y).then_some((k, id)))
    }

    /// Visits `hits` candidates at `(x, y)` in reverse paint order until `Break`.
    #[inline]
    #[doc(hidden)] pub fn for_each_hit_rev_at(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4]) -> ControlFlow<()>) {
        self.find_hit_index_at_dyn(x, y, &mut |_, id, r| f(id, r).is_break());
    }

    /// Visits `hits` candidates at `(x, y)` in ascending paint order.
    #[inline]
    #[doc(hidden)] pub fn for_each_hit_at(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4])) {
        self.for_each_hit_at_dyn(x, y, &mut f);
    }

    #[inline(never)]
    fn for_each_hit_at_dyn(&self, x: f32, y: f32, visit: HitVisit<'_>) {
        if self.paint.has_active_retained_layers() {
            self.for_each_hit_with_presented(x, y, visit);
            return;
        }
        self.for_each_base_hit_at_dyn(x, y, visit);
    }

    /// Walks `wheel_hits` matching `(x, y)` in reverse paint order, returning the first `Some(T)`.
    #[inline]
    #[doc(hidden)] pub fn find_wheel_hit_at<T>(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        let mut out = None;
        self.find_wheel_hit_at_dyn(x, y, &mut |id, r| {
            out = f(id, r);
            out.is_some()
        });
        out
    }

    #[inline(never)]
    fn find_wheel_hit_at_dyn(&self, x: f32, y: f32, visit: HitPred<'_>) -> bool {
        if self.paint.has_active_retained_layers() {
            return self
                .find_wheel_hit_with_presented(x, y, |id, r| visit(id, r).then_some(()))
                .is_some();
        }
        self.find_rev_in_grid(GridKind::Wheel, &self.hit.wheel_hits, x, y, |&e| e, |_, &(id, r)| visit(id, r))
    }

    /// Topmost `help_hits` entry at `(x, y)` satisfying `contains`.
    #[inline]
    #[doc(hidden)] pub fn top_help_at(
        &self,
        x: f32,
        y: f32,
        mut contains: impl FnMut(NodeId, [f32; 4], Option<usize>) -> bool,
    ) -> Option<(NodeId, usize, Option<usize>)> {
        self.top_help_at_dyn(x, y, &mut contains)
    }

    #[inline(never)]
    fn top_help_at_dyn(
        &self,
        x: f32,
        y: f32,
        contains: HelpPred<'_>,
    ) -> Option<(NodeId, usize, Option<usize>)> {
        if self.paint.has_active_retained_layers() {
            return self.top_help_with_presented(x, y, contains);
        }
        let mut out = None;
        self.find_rev_in_grid(
            GridKind::Help,
            &self.hit.help_hits,
            x,
            y,
            |&(id, r, _, _)| (id, r),
            |_, &(id, r, seq, link)| {
                if contains(id, r, link) {
                    out = Some((id, seq, link));
                    true
                } else {
                    false
                }
            },
        );
        out
    }

    /// Walks `drop_hits` matching `(x, y)` in reverse paint order, returning the first `Some(T)`.
    #[inline]
    #[doc(hidden)] pub fn find_drop_hit_at<T>(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4], usize) -> Option<T>) -> Option<T> {
        let mut out = None;
        self.find_drop_hit_at_dyn(x, y, &mut |id, r, seq| {
            out = f(id, r, seq);
            out.is_some()
        });
        out
    }

    #[inline(never)]
    fn find_drop_hit_at_dyn(&self, x: f32, y: f32, visit: DropHitPred<'_>) {
        self.find_rev_in_grid(
            GridKind::Drops,
            &self.hit.drop_hits,
            x,
            y,
            |&(id, r, _)| (id, r),
            |_, &(id, r, seq)| visit(id, r, seq),
        );
    }

    /// Visits `drop_hits` candidates at `(x, y)` in reverse paint order.
    #[inline]
    fn for_each_drop_hit_rev_at(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4])) {
        self.find_drop_hit_at_dyn(x, y, &mut |id, r, _| {
            f(id, r);
            false
        });
    }

    /// Topmost resolved hit or drop zone at `(x, y)`: whichever painted later wins.
    #[inline]
    #[doc(hidden)] pub fn top_drop_or_hit_at(
        &self,
        x: f32,
        y: f32,
        mut resolve: impl FnMut(NodeId) -> Option<usize>,
    ) -> Option<usize> {
        self.top_drop_or_hit_at_dyn(x, y, &mut resolve)
    }

    #[inline(never)]
    fn top_drop_or_hit_at_dyn(
        &self,
        x: f32,
        y: f32,
        resolve: NodeResolve<'_>,
    ) -> Option<usize> {
        let hit = self.find_hit_index_at(x, y, |k, id, r| {
            self.hit_contains(id, r, x, y).then(|| resolve(id)).flatten().map(|i| (k, i))
        });
        let mut zone = None;
        self.find_rev_in_grid(
            GridKind::Drops,
            &self.hit.drop_hits,
            x,
            y,
            |&(id, r, _)| (id, r),
            |drop_idx, &(id, r, seq)| {
                if self.hit_contains(id, r, x, y)
                    && let Some(i) = resolve(id)
                {
                    zone = Some((self.unified_drop_seq(seq, drop_idx), i));
                    true
                } else {
                    false
                }
            },
        );
        match (hit, zone) {
            (Some((k, h)), Some((seq, z))) => Some(if k >= seq { h } else { z }),
            (h, z) => h.or(z).map(|(_, i)| i),
        }
    }

    /// Every resolved hit and/or drop target at `(x, y)`, topmost first in paint order, with each
    /// node listed once even when it has multiple hit rects or appears in both lists.
    #[inline]
    #[doc(hidden)] pub fn collect_hits_at(
        &self,
        x: f32,
        y: f32,
        interactive: bool,
        drop_targets: bool,
        mut resolve: impl FnMut(NodeId) -> Option<usize>,
        out: &mut Vec<usize>,
    ) {
        self.collect_hits_at_dyn(x, y, interactive, drop_targets, &mut resolve, out);
    }

    #[inline(never)]
    fn collect_hits_at_dyn(
        &self,
        x: f32,
        y: f32,
        interactive: bool,
        drop_targets: bool,
        resolve: NodeResolve<'_>,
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
                let spatial_on = self.paint.spatial.is_active();
                let use_h = !(spatial_on && !self.hit.spatial_runs.is_empty())
                    && self.should_use_grid(self.hit.hits.len(), x, y);
                let use_d = !(spatial_on && !self.hit.drop_spatial_runs.is_empty())
                    && self.should_use_grid(self.hit.drop_hits.len(), x, y);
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
    #[doc(hidden)] pub fn node_in_hits_at(&self, id: NodeId, x: f32, y: f32) -> bool {
        self.find_hit_at(x, y, |hid, r| (hid == id && self.hit_contains(hid, r, x, y)).then_some(())).is_some()
    }

    /// Whether `id` has a drop-target hit rect containing `(x, y)` this frame.
    #[inline]
    #[doc(hidden)] pub fn node_in_drop_hits_at(&self, id: NodeId, x: f32, y: f32) -> bool {
        self.find_drop_hit_at(x, y, |hid, r, _| (hid == id && self.hit_contains(hid, r, x, y)).then_some(())).is_some()
    }

    /// Whether `id` appears anywhere in the current frame's base `hit.hits` list, using a
    /// lazily cached `NodeId` set (`O(1)` lookup) once `hits.len() >= GRID_THRESHOLD`.
    #[inline]
    #[doc(hidden)] pub fn has_base_hit_id(&self, id: NodeId) -> bool {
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
            #[cfg(any(test, feature = "test-helpers"))]
            { grids.present_hits.rebuilds += 1; }
        }
        let borrow = self.hit.grids.borrow();
        borrow.as_deref().is_some_and(|g| g.present_hits.ids.contains(&id))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn present_hits_rebuilds(&self) -> usize {
        self.hit.grids.borrow().as_deref().map_or(0, |g| g.present_hits.rebuilds)
    }

    /// Whether `id` has any hit rects this frame, and if so whether any contains `(x, y)`.
    #[inline]
    #[doc(hidden)] pub fn has_node_hit_at(&self, id: NodeId, x: f32, y: f32) -> Option<bool> {
        if let Some(hit) = self.has_retained_node_hit_at(id, x, y) { return Some(hit); }
        if self.node_in_hits_at(id, x, y) {
            return Some(true);
        }
        self.has_base_hit_id(id).then_some(false)
    }
}
