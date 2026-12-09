//! Reusable per-commit scratch buffers for `apply` and `prune_exited`, plus fast clearing of the
//! previous commit's `Node` buffer without walking `moved` memo spans.
use super::*;

#[inline]
pub(in crate::runtime) fn take_cleared<T>(v: &mut Vec<T>) -> Vec<T> {
    let mut out = std::mem::take(v);
    out.clear();
    out
}

#[derive(Default)]
pub(crate) struct ApplyScratch {
    pub(in crate::runtime) culled: Vec<bool>,
    pub(in crate::runtime) concealed: Vec<bool>,
    pub(in crate::runtime) rows: Vec<usize>,
    pub(in crate::runtime) new_ids: Vec<NodeId>,
    pub(in crate::runtime) new_set: HashSet<NodeId>,
    pub(in crate::runtime) order: Vec<NodeId>,
    pub(in crate::runtime) order_seen: HashSet<NodeId>,
    pub(in crate::runtime) time_scales: Vec<f32>,
    pub(in crate::runtime) arrivals: Vec<(Rc<str>, usize, bool)>,
    pub(in crate::runtime) mounted: Vec<bool>,
    pub(in crate::runtime) slid: Vec<bool>,
    pub(in crate::runtime) top_moved: Vec<f32>,
    pub(in crate::runtime) rides_y: Vec<bool>,
    pub(in crate::runtime) parent_dh: Vec<f32>,
    /// Per node: held at its landing width this commit (`El::hold_landing_width`).
    pub(in crate::runtime) held: Vec<bool>,
    /// Per parent node: unkeyed direct child counts in the previous and current commits.
    /// Kept zeroed between commits by resetting only `unkeyed_touched` indices.
    pub(in crate::runtime) old_unkeyed: Vec<u32>,
    pub(in crate::runtime) new_unkeyed: Vec<u32>,
    /// Parent indices touched during the current `check_unkeyed_shifts` call.
    pub(in crate::runtime) unkeyed_touched: Vec<usize>,
    /// Per node: reused unkeyed `Position::Absolute` sibling whose frame must snap this commit.
    pub(in crate::runtime) unkeyed_snap: Vec<bool>,
    pub(in crate::runtime) old_ids: Vec<NodeId>,
    pub(in crate::runtime) moved_spans: Vec<(usize, usize)>,
    pub(in crate::runtime) remap: Vec<Option<usize>>,
    /// `TextSystem::layout_id` of each old single-layout text released by `release_kept_layouts`,
    /// indexed by old node index, so `apply` can check whether a rebuilt text kept the same layout.
    pub(in crate::runtime) released_layouts: Vec<Option<(NodeId, crate::text::LayoutId)>>,
    /// Whether the currently committed `tree.nodes` contains any revealed secure field or
    /// redacted text, gating `apply`'s conceal-detection scan. Retained across `rest()`.
    pub(in crate::runtime) has_revealed: bool,
    /// Shared lazily-built index of `self.tree.nodes` (`old_nodes`) across `apply` passes.
    pub(in crate::runtime) old_finder: paint_tracks::Finder,
    /// Reusable buffer for removed nodes needing `hover_pruned` notification; always cleared
    /// before `apply` returns so no old `Node`s or references are retained between commits.
    pub(in crate::runtime) pruned: Vec<Node>,
    /// What `unseen_before_and_after` works in.
    pub(in crate::runtime) unseen: crate::runtime::motion::unseen_presence::UnseenScratch,
    /// Sparse feature indices of the previously committed present tree, reused across memo spans.
    pub(in crate::runtime) prev_summary: super::apply::scan::TreeScanSummary,
    /// Reusable buffer for building the incoming commit's sparse feature indices.
    pub(in crate::runtime) next_summary: super::apply::scan::TreeScanSummary,
    /// Node IDs mounted or re-entered in a non-`Present` phase, pruned in O(|entering|) before
    /// `clean_apply_spans` so reused nodes avoid per-node `scene.phase` map probes.
    pub(in crate::runtime) entering_ids: HashSet<NodeId>,
    /// Structural snapshot of the last `update_layer_paint_order` pass.
    pub(in crate::runtime) layer_order_guard: super::apply::scan::LayerOrderGuard,
    /// `Scene::mutation_gen()` observed at the end of the previous `apply`, guarding
    /// `assume_old_present` against external mutations through `Runtime::scene`.
    pub(in crate::runtime) last_apply_scene_gen: Option<u64>,
}

impl CommitState {
    #[inline]
    pub(in crate::runtime) fn summary_ready_for_apply(
        &self,
        nodes_gen: u64,
        present_len: usize,
        total_len: usize,
        nodes_ptr: usize,
    ) -> bool {
        self.apply_scratch.prev_summary.is_ready_for_apply(nodes_gen, present_len, total_len, nodes_ptr)
    }

    #[inline]
    pub(in crate::runtime) fn advance_summary_gen(&mut self, nodes_gen: u64, ready_for_apply: bool) {
        self.apply_scratch.prev_summary.advance_gen(nodes_gen, ready_for_apply);
    }

    #[inline]
    pub(in crate::runtime) fn prev_summary_inputs(&self) -> &[usize] {
        &self.apply_scratch.prev_summary.flags.inputs
    }

    #[inline]
    pub(in crate::runtime) fn prev_summary_return_to(&self) -> &[usize] {
        &self.apply_scratch.prev_summary.flags.return_to
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn has_revealed(&self) -> bool {
        self.apply_scratch.has_revealed
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn set_has_revealed(&mut self, revealed: bool) {
        self.apply_scratch.has_revealed = revealed;
    }
}

impl ApplyScratch {
    pub(in crate::runtime) fn rest(&mut self) {
        use crate::runtime::rest::{shrink_clear, shrink_set};
        shrink_clear(&mut self.culled, 64);
        shrink_clear(&mut self.concealed, 64);
        shrink_clear(&mut self.rows, 64);
        shrink_clear(&mut self.new_ids, 64);
        self.new_set.clear();
        shrink_set(&mut self.new_set, 64);
        shrink_clear(&mut self.order, 64);
        self.order_seen.clear();
        shrink_set(&mut self.order_seen, 64);
        shrink_clear(&mut self.time_scales, 64);
        shrink_clear(&mut self.arrivals, 64);
        shrink_clear(&mut self.mounted, 64);
        shrink_clear(&mut self.slid, 64);
        shrink_clear(&mut self.top_moved, 64);
        shrink_clear(&mut self.rides_y, 64);
        shrink_clear(&mut self.parent_dh, 64);
        shrink_clear(&mut self.held, 64);
        shrink_clear(&mut self.old_unkeyed, 64);
        shrink_clear(&mut self.new_unkeyed, 64);
        shrink_clear(&mut self.unkeyed_touched, 64);
        shrink_clear(&mut self.unkeyed_snap, 64);
        shrink_clear(&mut self.old_ids, 64);
        shrink_clear(&mut self.moved_spans, 64);
        shrink_clear(&mut self.remap, 64);
        shrink_clear(&mut self.released_layouts, 64);
        self.old_finder.rest();
        shrink_clear(&mut self.pruned, 16);
        self.unseen.rest();
        self.prev_summary.rest();
        self.next_summary.rest_clear();
        shrink_set(&mut self.entering_ids, 16);
    }

    pub(in crate::runtime) fn estimated_bytes(&self) -> usize {
        self.culled.capacity() * size_of::<bool>()
            + self.concealed.capacity() * size_of::<bool>()
            + self.rows.capacity() * size_of::<usize>()
            + self.new_ids.capacity() * size_of::<NodeId>()
            + self.new_set.capacity() * size_of::<NodeId>()
            + self.order.capacity() * size_of::<NodeId>()
            + self.order_seen.capacity() * size_of::<NodeId>()
            + self.time_scales.capacity() * size_of::<f32>()
            + self.arrivals.capacity() * size_of::<(Rc<str>, usize, bool)>()
            + self.mounted.capacity() * size_of::<bool>()
            + self.slid.capacity() * size_of::<bool>()
            + self.top_moved.capacity() * size_of::<f32>()
            + self.rides_y.capacity() * size_of::<bool>()
            + self.parent_dh.capacity() * size_of::<f32>()
            + self.held.capacity() * size_of::<bool>()
            + self.old_unkeyed.capacity() * size_of::<u32>()
            + self.new_unkeyed.capacity() * size_of::<u32>()
            + self.unkeyed_touched.capacity() * size_of::<usize>()
            + self.unkeyed_snap.capacity() * size_of::<bool>()
            + self.old_ids.capacity() * size_of::<NodeId>()
            + self.moved_spans.capacity() * size_of::<(usize, usize)>()
            + self.remap.capacity() * size_of::<Option<usize>>()
            + self.released_layouts.capacity() * size_of::<Option<(NodeId, crate::text::LayoutId)>>()
            + self.pruned.capacity() * size_of::<Node>()
            + self.entering_ids.capacity() * size_of::<NodeId>()
            + self.prev_summary.estimated_bytes()
            + self.next_summary.estimated_bytes()
    }
}

/// Drops the un-moved `Node`s in `old_nodes` and returns the empty `Vec<Node>` allocation for the
/// next commit's `flatten`, skipping `moved` memo spans whose placeholders own nothing.
#[allow(unsafe_code)]
pub(in crate::runtime) fn clear_old_nodes(
    mut old_nodes: Vec<Node>,
    reused: &[memo_reuse::ReusedSpan],
    spans_scratch: &mut Vec<(usize, usize)>,
) -> Vec<Node> {
    let len = old_nodes.len();
    if len == 0 {
        return old_nodes;
    }
    spans_scratch.clear();
    spans_scratch.extend(reused.iter().filter(|s| s.moved && s.len > 0).map(|s| (s.old_start, s.len)));
    if spans_scratch.is_empty() {
        old_nodes.clear();
        return old_nodes;
    }
    if !spans_scratch.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0) {
        spans_scratch.sort_unstable_by_key(|s| s.0);
    }
    let ptr = old_nodes.as_mut_ptr();
    // SAFETY: `0..len` was initialized; every slot inside a `moved` span holds a `Node::moved_stub`
    // with zero heap allocations or reference counts (asserted in debug builds), and every slot
    // outside those spans is dropped once via `drop_in_place` after `set_len(0)` prevents unwinds
    // from double-dropping.
    unsafe {
        old_nodes.set_len(0);
        let mut cur = 0usize;
        for &(start, slen) in spans_scratch.iter() {
            let s = start.min(len);
            while cur < s {
                std::ptr::drop_in_place(ptr.add(cur));
                cur += 1;
            }
            let end = (start + slen).min(len);
            #[cfg(debug_assertions)]
            for k in s..end {
                let stub = &*ptr.add(k);
                debug_assert!(
                    stub.is_moved_stub()
                        && stub.path.is_empty()
                        && stub.path.as_rc().is_none()
                        && stub.key.is_none()
                        && stub.text().is_none()
                        && stub.text_layout().is_none()
                        && stub.input.is_none()
                        && stub.focus.is_empty()
                        && stub.handlers.is_empty()
                        && stub.cold.is_empty()
                        && stub.vis.cold.is_empty()
                );
            }
            if end > cur {
                cur = end;
            }
        }
        while cur < len {
            std::ptr::drop_in_place(ptr.add(cur));
            cur += 1;
        }
    }
    old_nodes
}
