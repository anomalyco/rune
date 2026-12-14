use std::ops::ControlFlow;

use super::*;

impl RuntimeCore {
    #[inline]
    pub(in crate::runtime::input::hit) fn should_use_grid(&self, len: usize, x: f32, y: f32) -> bool {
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
    pub(in crate::runtime::input::hit) fn grid_stamp<T>(&self, slice: &[T]) -> GridStamp {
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

    #[cold]
    #[inline(never)]
    pub(in crate::runtime::input::hit) fn rebuild_grid<T>(
        &self,
        kind: GridKind,
        stamp: GridStamp,
        slice: &[T],
        mut entry_of: impl FnMut(&T) -> (NodeId, [f32; 4]),
    ) {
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

    pub(in crate::runtime::input::hit) fn ensure_grid<T>(&self, kind: GridKind, slice: &[T], entry_of: impl FnMut(&T) -> (NodeId, [f32; 4])) {
        let stamp = self.grid_stamp(slice);
        let fresh = self.hit.grids.borrow().as_deref().is_some_and(|g| g.get(kind).is_fresh(stamp));
        if fresh {
            return;
        }
        self.rebuild_grid(kind, stamp, slice, entry_of);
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
        let stamp = self.grid_stamp(slice);
        let borrow = {
            let b = self.hit.grids.borrow();
            if b.as_deref().is_some_and(|g| g.get(kind).is_fresh(stamp)) {
                b
            } else {
                drop(b);
                self.rebuild_grid(kind, stamp, slice, entry_of);
                self.hit.grids.borrow()
            }
        };
        let Some(query) = borrow.as_deref().and_then(|g| g.get(kind).query_fast(x, y)) else {
            drop(borrow);
            return slice.iter().enumerate().rev().find_map(|(k, e)| f(k, e));
        };
        match query {
            GridQuery::Single(indices) => {
                for &idx in indices.iter().rev() {
                    let idx = idx as usize;
                    if let Some(out) = f(idx, &slice[idx]) {
                        return Some(out);
                    }
                }
                None
            }
            GridQuery::Multi(slices) => {
                let mut cur = RevCursor::Grid(slices);
                while let Some(idx) = cur.next() {
                    if let Some(out) = f(idx, &slice[idx]) {
                        return Some(out);
                    }
                }
                None
            }
        }
    }

    #[inline]
    pub(in crate::runtime::input::hit) fn find_base_hit_index_at<T>(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        self.find_rev_in_grid(GridKind::Hits, &self.hit.hits, x, y, |&e| e, |k, &(id, r)| f(k, id, r))
    }

    #[inline]
    pub(in crate::runtime::input::hit) fn for_each_base_hit_at(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4])) {
        let slice = &self.hit.hits;
        if !self.should_use_grid(slice.len(), x, y) {
            for &(id, r) in slice { f(id, r); }
            return;
        }
        let stamp = self.grid_stamp(slice);
        let borrow = {
            let b = self.hit.grids.borrow();
            if b.as_deref().is_some_and(|g| g.hits.is_fresh(stamp)) {
                b
            } else {
                drop(b);
                self.rebuild_grid(GridKind::Hits, stamp, slice, |&e| e);
                self.hit.grids.borrow()
            }
        };
        let Some(query) = borrow.as_deref().and_then(|g| g.hits.query_fast(x, y)) else {
            drop(borrow);
            for &(id, r) in slice { f(id, r); }
            return;
        };
        match query {
            GridQuery::Single(indices) => {
                for &idx in indices {
                    let (id, r) = slice[idx as usize];
                    f(id, r);
                }
            }
            GridQuery::Multi(mut slices) => {
                while let Some(idx) = pop_min(&mut slices) {
                    let (id, r) = slice[idx];
                    f(id, r);
                }
            }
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
    pub(in crate::runtime::input::hit) fn for_each_hit_rev_at(&self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4]) -> ControlFlow<()>) {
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
