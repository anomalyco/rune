//! Bounded reusable scratch buffers and indexed text / `aspect_fit` scan helpers for in-place
//! [`super`] `live_size` and `live_text_reflow` passes.
//!
//! Index lists are cleared and rebuilt from `nodes[..present_len]` during the existing geometry
//! snapshot pass on every pass (never cached across commits), fall back to full-tree scans on any
//! membership mismatch, preserve exact ascending tree order where both `aspect_fit` and
//! text apply, and shrink to bounded floors during `FrameState::rest()` (`trim_unused` / `rest`).

use super::super::*;

/// Fast O(1) membership stamp recorded when [`LiveSizeScratch`] snapshots a slice so
/// [`LiveSizeScratch::can_use_indices`] rejects length changes, cross-commit slices, subtree
/// shifts, and same-length replacements whose boundary node IDs differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IndexStamp {
    #[doc(hidden)] pub commit_gen: u64,
    subroot: usize,
    nodes_len: usize,
    first_id: Option<NodeId>,
    last_id: Option<NodeId>,
}

impl IndexStamp {
    #[inline]
    fn for_slice(nodes: &[Node], subroot: usize, commit_gen: u64) -> Self {
        Self {
            commit_gen,
            subroot,
            nodes_len: nodes.len(),
            first_id: nodes.first().map(|n| n.id),
            last_id: nodes.last().map(|n| n.id),
        }
    }
}

/// Bounded reusable scratch buffers for in-place `live_size` and `live_text_reflow` passes.
#[derive(Default)]
#[doc(hidden)] pub struct LiveSizeScratch {
    #[doc(hidden)] pub prev: Vec<(MRect, [f32; 4])>,
    #[doc(hidden)] pub text_nodes: Vec<usize>,
    #[doc(hidden)] pub aspect_fit_nodes: Vec<usize>,
    #[doc(hidden)] pub released_text: text_layout::ReleasedTextMap,
    #[doc(hidden)] pub saved_flags: Vec<types::NodeGeomFlags>,
    #[doc(hidden)] pub has_trailing: bool,
    #[doc(hidden)] pub has_auto_line_widgets: bool,
    stamp: Option<IndexStamp>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub force_full_scan: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub disable_text_layout_reuse: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub bump_epoch_once_in_relayout: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub retry_merge_runs: usize,
}

impl LiveSizeScratch {
    /// Clears per-pass contents while keeping allocated capacity warm across consecutive drag frames.
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.prev.clear();
        self.text_nodes.clear();
        self.aspect_fit_nodes.clear();
        self.released_text.clear();
        self.saved_flags.clear();
        self.has_trailing = false;
        self.has_auto_line_widgets = false;
        self.stamp = None;
    }

    #[inline]
    #[doc(hidden)] pub fn reuse_text_layouts(&self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        {
            !self.disable_text_layout_reuse
        }
        #[cfg(not(any(test, feature = "test-helpers")))]
        {
            true
        }
    }

    #[inline]
    fn collect_indices(&self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        {
            !self.force_full_scan
        }
        #[cfg(not(any(test, feature = "test-helpers")))]
        {
            true
        }
    }

    /// Snapshots `(local, inset)` for `nodes` and simultaneously collects present text and
    /// `aspect_fit` node indices in ascending tree order, stamped with `(commit_gen, nodes.len())`
    /// and boundary node IDs.
    #[doc(hidden)] pub fn snapshot(&mut self, nodes: &[Node], geom: types::NodeGeom<'_>, commit_gen: u64) {
        self.clear();
        self.prev.reserve(nodes.len());
        let collect = self.collect_indices();
        for (i, n) in nodes.iter().enumerate() {
            self.prev.push((geom.local(nodes, i), geom.inset(n)));
            if collect {
                if let Some(spec) = n.text_spec() {
                    self.text_nodes.push(i);
                    if spec.cold.trailing_last_line.is_some() {
                        self.has_trailing = true;
                    }
                    if inline::has_auto_line_widgets(spec) {
                        self.has_auto_line_widgets = true;
                    }
                }
                if n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.aspect_fit.is_some()) {
                    self.aspect_fit_nodes.push(i);
                }
            }
        }
        self.stamp = collect.then(|| IndexStamp::for_slice(nodes, 0, commit_gen));
    }

    /// Snapshots `(local, inset)` for a contiguous subtree slice `nodes[subroot..sub_end]` and
    /// collects present text indices (as full-tree indices `subroot + offset`) in ascending order.
    #[doc(hidden)] pub fn snapshot_subtree(&mut self, all_nodes: &[Node], slice: &[Node], geom: types::NodeGeom<'_>, subroot: usize, commit_gen: u64) {
        self.clear();
        self.prev.reserve(slice.len());
        let collect = self.collect_indices();
        for (offset, n) in slice.iter().enumerate() {
            self.prev.push((geom.local(all_nodes, subroot + offset), geom.inset(n)));
            if collect && let Some(spec) = n.text_spec() {
                self.text_nodes.push(subroot + offset);
                if spec.cold.trailing_last_line.is_some() {
                    self.has_trailing = true;
                }
                if inline::has_auto_line_widgets(spec) {
                    self.has_auto_line_widgets = true;
                }
            }
        }
        self.stamp = collect.then(|| IndexStamp::for_slice(slice, subroot, commit_gen));
    }

    /// Whether the collected index lists match `nodes` for `commit_gen`, falling back to
    /// full-tree scans on any length, commit-generation, or boundary-membership mismatch (or when
    /// `force_full_scan` is enabled in tests).
    #[inline]
    #[doc(hidden)] pub fn can_use_indices(&self, nodes: &[Node], commit_gen: u64) -> bool {
        self.collect_indices()
            && self.stamp == Some(IndexStamp::for_slice(nodes, 0, commit_gen))
            && self.prev.len() == nodes.len()
            && self.text_nodes.last().is_none_or(|&i| i < nodes.len())
            && self.aspect_fit_nodes.last().is_none_or(|&i| i < nodes.len())
    }

    /// Whether the collected subtree index list matches `slice` at `(subroot, commit_gen)`.
    #[inline]
    #[doc(hidden)] pub fn can_use_subtree_indices(
        &self,
        slice: &[Node],
        subroot: usize,
        commit_gen: u64,
    ) -> bool {
        let sub_end = subroot.saturating_add(slice.len());
        self.collect_indices()
            && self.stamp == Some(IndexStamp::for_slice(slice, subroot, commit_gen))
            && self.prev.len() == slice.len()
            && self.text_nodes.first().is_none_or(|&i| i >= subroot)
            && self.text_nodes.last().is_none_or(|&i| i < sub_end)
    }

    /// Clears and shrinks scratch buffers to bounded floors during rest and periodic trim.
    #[doc(hidden)] pub fn rest(&mut self) {
        self.has_trailing = false;
        self.has_auto_line_widgets = false;
        self.stamp = None;
        crate::runtime::rest::shrink_clear(&mut self.prev, 64);
        crate::runtime::rest::shrink_clear(&mut self.text_nodes, 64);
        crate::runtime::rest::shrink_clear(&mut self.aspect_fit_nodes, 16);
        crate::runtime::rest::shrink_clear(&mut self.saved_flags, 64);
        self.released_text.clear();
        if self.released_text.capacity() > 64 {
            self.released_text.shrink_to(64);
        }
    }
}

#[inline]
fn reset_aspect_fit_node(taffy: &mut LayoutEngine, nodes: &[Node], i: usize) {
    if let Some(fit) = nodes[i].cold.get().and_then(|c| c.aspect_fit.as_deref()) {
        let parent_row = nodes[i].parent().is_some_and(|p| {
            matches!(
                taffy.style(nodes[p].taffy).flex_direction(),
                FlexDirection::Row | FlexDirection::RowReverse
            )
        });
        taffy.set_style_and_mark_ancestors(
            nodes[i].taffy,
            fit_room(&fit.1, parent_row),
            std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
        );
    }
}

#[doc(hidden)] pub fn reset_aspect_fit_nodes(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    aspect_fit_nodes: Option<&[usize]>,
) {
    if let Some(indices) = aspect_fit_nodes {
        for &i in indices {
            reset_aspect_fit_node(taffy, nodes, i);
        }
    } else {
        for i in 0..nodes.len() {
            reset_aspect_fit_node(taffy, nodes, i);
        }
    }
}

#[doc(hidden)] pub fn mark_stale_text_dirty(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    text_nodes: Option<&[usize]>,
    text_epoch: u64,
) {
    let mark = |taffy: &mut LayoutEngine, n: &Node| {
        if n.text().is_some_and(|t| t.redacted || n.text_epoch() != text_epoch) {
            taffy.mark_dirty_and_ancestors(
                n.taffy,
                std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
            );
        }
    };
    if let Some(indices) = text_nodes {
        for &i in indices {
            mark(taffy, &nodes[i]);
        }
    } else {
        for n in nodes {
            mark(taffy, n);
        }
    }
}

#[doc(hidden)] pub fn mark_all_text_dirty(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    text_nodes: Option<&[usize]>,
) {
    let mark = |taffy: &mut LayoutEngine, n: &Node| {
        if n.has_text() {
            taffy.mark_dirty_and_ancestors(
                n.taffy,
                std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
            );
        }
    };
    if let Some(indices) = text_nodes {
        for &i in indices {
            mark(taffy, &nodes[i]);
        }
    } else {
        for n in nodes {
            mark(taffy, n);
        }
    }
}

#[doc(hidden)] pub fn fit_aspect_fit_nodes(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    aspect_fit_nodes: Option<&[usize]>,
) -> bool {
    let mut fit_one = |n: &Node| -> bool {
        let Some(fit) = n.cold.get().and_then(|c| c.aspect_fit.as_deref()) else {
            return false;
        };
        let style = fitted(fit.0, &fit.1, taffy.box_layout(n.taffy).size());
        taffy.set_style_and_mark_ancestors(
            n.taffy,
            style,
            std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
        );
        true
    };
    let mut refit = false;
    if let Some(indices) = aspect_fit_nodes {
        for &i in indices {
            refit |= fit_one(&nodes[i]);
        }
    } else {
        for n in nodes {
            refit |= fit_one(n);
        }
    }
    refit
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn measure_trailing(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    overrides: &HashMap<NodeId, MRect>,
    text: &mut TextSystem,
    scale: f32,
    released: &mut text_layout::ReleasedTextMap,
    reuse_text: bool,
) -> Vec<(usize, [f32; 2])> {
    if reuse_text {
        inline::measure_trailing_children_recording(taffy, nodes, tables, overrides, text, scale, released)
    } else {
        inline::measure_trailing_children(taffy, nodes, tables, text, scale)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn measure_auto_line_widgets(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    overrides: &HashMap<NodeId, MRect>,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    released: &mut text_layout::ReleasedTextMap,
    reuse_text: bool,
) -> bool {
    if reuse_text {
        inline::measure_auto_line_widgets_recording(
            taffy,
            nodes,
            tables,
            overrides,
            text,
            scale,
            trailing_sizes,
            released,
        )
    } else {
        inline::measure_auto_line_widgets_mut(taffy, nodes, tables, text, scale, trailing_sizes, None)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn compute_layout(
    taffy: &mut LayoutEngine,
    root: SlotId,
    room: Size<AvailableSpace>,
    subtree: bool,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    overrides: &HashMap<NodeId, MRect>,
    range: std::ops::Range<usize>,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    released: &mut text_layout::ReleasedTextMap,
    reuse_text: bool,
) {
    if reuse_text {
        text_layout::compute_layout_with_trailing_live(
            taffy, root, room, subtree, nodes, tables, overrides, range, text, scale, trailing_sizes, released,
        );
    } else if subtree {
        text_layout::compute_subtree_layout_with_trailing(
            taffy, root, room, nodes, tables, text, scale, trailing_sizes,
        );
    } else {
        text_layout::compute_layout_with_trailing(
            taffy, root, room, nodes, tables, text, scale, trailing_sizes,
        );
    }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn relayout_text_nodes(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    overrides: &mut HashMap<NodeId, MRect>,
    prev: &[(MRect, [f32; 4])],
    text_nodes: Option<&[usize]>,
    mut released_text: Option<&mut text_layout::ReleasedTextMap>,
    cur_epoch: u64,
    scale: f32,
) -> bool {
    let mut any_kept = false;
    if let Some(indices) = text_nodes {
        for &i in indices {
            if nodes[i].has_text() {
                let (old_local, old_inset) = prev.get(i).copied().unwrap_or((MRect::ZERO, [0.0; 4]));
                any_kept |= super::reflow::relayout_text_node(
                    taffy, text, nodes, tables, overrides, i, old_local, old_inset, released_text.as_deref_mut(), cur_epoch, scale,
                );
            }
        }
    } else {
        for i in 0..nodes.len() {
            if nodes[i].has_text() {
                let (old_local, old_inset) = prev.get(i).copied().unwrap_or((MRect::ZERO, [0.0; 4]));
                any_kept |= super::reflow::relayout_text_node(
                    taffy, text, nodes, tables, overrides, i, old_local, old_inset, released_text.as_deref_mut(), cur_epoch, scale,
                );
            }
        }
    }
    any_kept
}

/// Resets `aspect_fit` nodes and marks text nodes dirty for a font-epoch retry pass, merging the
/// sorted index lists in ascending tree order (running `aspect_fit` before `text` on any node
/// that has both) so call order matches a full `0..nodes.len()` walk identically.
#[doc(hidden)] pub fn reset_aspect_fit_and_mark_text_dirty(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    indices: Option<(&[usize], &[usize])>,
) {
    if let Some((aspect_fit_nodes, text_nodes)) = indices {
        let (mut fi, mut ti) = (0usize, 0usize);
        while fi < aspect_fit_nodes.len() || ti < text_nodes.len() {
            let next_f = aspect_fit_nodes.get(fi).copied().unwrap_or(usize::MAX);
            let next_t = text_nodes.get(ti).copied().unwrap_or(usize::MAX);
            let i = next_f.min(next_t);
            if next_f == i {
                fi += 1;
                reset_aspect_fit_node(taffy, nodes, i);
            }
            if next_t == i {
                ti += 1;
                if nodes[i].has_text() {
                    taffy.mark_dirty_and_ancestors(
                        nodes[i].taffy,
                        std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                    );
                }
            }
        }
    } else {
        for i in 0..nodes.len() {
            reset_aspect_fit_node(taffy, nodes, i);
            if nodes[i].has_text() {
                taffy.mark_dirty_and_ancestors(
                    nodes[i].taffy,
                    std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                );
            }
        }
    }
}
