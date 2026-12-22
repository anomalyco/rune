//! Compact per-tree index of sticky node indices (`n.sticky.is_some()`) and painted positive
//! vertical sticky shifts (`stuck_xy[1] > 0.0`), so `stuck_cover_for` and
//! `sticky_cover_in_viewport` iterate only the handful of active sticky elements (`O(sticky)`)
//! instead of scanning all nodes.

use super::super::*;

/// Compact index of nodes carrying `El::sticky_*` in the current tree plus the exact node indices
/// that received a positive painted vertical sticky shift (`stuck_xy[1] > 0.0`) on the last paint
/// pass.
#[derive(Default)]
#[doc(hidden)] pub struct StickyIndex {
    stamp: Option<(u64, usize, usize)>,
    #[doc(hidden)] pub indices: Vec<usize>,
    painted_stamp: Option<(usize, usize)>,
    #[doc(hidden)] pub painted: Vec<usize>,
}

impl StickyIndex {
    #[inline]
    #[doc(hidden)] pub fn update(
        &mut self,
        nodes_gen: u64,
        nodes: &[Node],
        present_sticky: &[usize],
        present_len: usize,
    ) {
        self.indices.clear();
        self.indices.extend_from_slice(present_sticky);
        for (offset, n) in nodes[present_len..].iter().enumerate() {
            if n.sticky.is_some() {
                self.indices.push(present_len + offset);
            }
        }
        self.stamp = Some((nodes_gen, nodes.len(), nodes.as_ptr() as usize));
    }

    /// Sparse-slot counterpart of [`Self::update`] scanning exiting slots via `tree`.
    #[inline]
    #[doc(hidden)] pub fn update_tree(
        &mut self,
        nodes_gen: u64,
        tree: &types::TreeState,
        present_sticky: &[usize],
    ) {
        self.indices.clear();
        self.indices.extend_from_slice(present_sticky);
        for i in tree.exiting_slots() {
            if tree.node(i).sticky.is_some() {
                self.indices.push(i);
            }
        }
        self.stamp = Some((nodes_gen, tree.slot_cap(), tree.storage_ptr()));
    }

    #[inline]
    #[doc(hidden)] pub fn indices_for(&self, nodes_gen: u64, tree: &types::TreeState) -> Option<&[usize]> {
        (self.stamp == Some((nodes_gen, tree.slot_cap(), tree.storage_ptr())))
            .then_some(self.indices.as_slice())
    }

    #[inline]
    #[doc(hidden)] pub fn clear_painted(&mut self) {
        self.painted.clear();
        self.painted_stamp = None;
    }

    #[inline]
    #[doc(hidden)] pub fn begin_paint(&mut self, stuck: &[[f32; 2]]) {
        self.painted.clear();
        self.painted_stamp = Some((stuck.as_ptr() as usize, stuck.len()));
    }

    #[inline]
    #[doc(hidden)] pub fn record_painted(&mut self, idx: usize) {
        self.painted.push(idx);
    }

    #[inline]
    #[doc(hidden)] pub fn painted_for(&self, stuck: &[[f32; 2]]) -> Option<&[usize]> {
        (self.painted_stamp == Some((stuck.as_ptr() as usize, stuck.len())))
            .then_some(self.painted.as_slice())
    }

    /// Trims oversized scratch capacity on idle rest without invalidating live entries.
    #[inline]
    #[doc(hidden)] pub fn shrink_to_fit(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.indices, 16);
        crate::runtime::rest::shrink_vec(&mut self.painted, 16);
    }
}

impl RuntimeCore {
    /// Visits every node index that received a positive painted vertical sticky shift
    /// (`scroll.stuck[j][1] > 0.0`) on the last paint pass in `O(painted)` time, falling back to
    /// `0..self.tree.nodes.len()` if `scroll.stuck` was swapped/cloned externally.
    #[inline]
    #[doc(hidden)] pub fn for_each_painted_stuck_y(&self, mut visit: impl FnMut(usize)) {
        if let Some(painted) = self.scroll.sticky_nodes.painted_for(&self.scroll.stuck) {
            for &j in painted {
                visit(j);
            }
            return;
        }
        for (j, _) in self.tree.walk_nodes() {
            visit(j);
        }
    }

    /// Visits candidate sticky node indices in `self.tree.nodes` in `O(sticky + holds)` when
    /// `sticky_nodes` matches the current tree, falling back to a tree scan otherwise. May visit
    /// a `Hold` node that also has `sticky.is_some()` twice; callers combine via idempotent `max`.
    #[inline]
    #[doc(hidden)] pub fn for_each_sticky_candidate(
        &self,
        min_exclusive: Option<usize>,
        mut visit: impl FnMut(usize),
    ) {
        if let Some(indices) = self.scroll.sticky_nodes.indices_for(self.tree.nodes_gen(), &self.tree) {
            let preorder = self.tree.fresh_input_indices().is_some_and(|idx| idx.preorder);
            let start = match min_exclusive {
                Some(s) if preorder => indices.partition_point(|&j| j <= s),
                _ => 0,
            };
            for &j in &indices[start..] {
                visit(j);
            }
            if self.scroll.requests.has_keeps() {
                for keep in self.scroll.requests.keeps() {
                    if let Some(hold) = &keep.hold
                        && let Some(j) = self.tree.find_path(&hold.path, |_| true)
                        && min_exclusive.is_none_or(|s| j != s && self.tree.contains_descendant(s, j))
                    {
                        visit(j);
                    }
                }
            }
            return;
        }
        match min_exclusive {
            Some(s) => {
                let s_present = self.tree.is_present(s);
                let mut cur = self.tree.walk_preorder_skip(s);
                cur.next();
                while let Some(j) = cur.next() {
                    if s_present && self.tree.is_exiting(j) {
                        cur.skip_subtree(j);
                        continue;
                    }
                    visit(j);
                }
            }
            None => {
                for j in self.tree.walk_present().chain(self.tree.exiting_slots()) {
                    visit(j);
                }
            }
        }
    }
}
