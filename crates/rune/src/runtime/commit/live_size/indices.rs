//! Bounded reusable scratch buffers and indexed text / `aspect_fit` scan helpers for in-place
//! [`super`] `live_size` and `live_text_reflow` passes.
//!
//! Index lists are cleared and rebuilt from `nodes[..present_len]` during the existing geometry
//! snapshot pass on every pass (never cached across commits), fall back to full-tree scans on any
//! membership length mismatch, preserve exact ascending tree order where both `aspect_fit` and
//! text apply, and shrink to bounded floors during `FrameState::rest()` (`trim_unused` / `rest`).

use super::super::*;

/// Bounded reusable scratch buffers for in-place `live_size` and `live_text_reflow` passes.
#[derive(Default)]
pub(in crate::runtime) struct LiveSizeScratch {
    pub(in crate::runtime) prev: Vec<(MRect, [f32; 4])>,
    pub(in crate::runtime) text_nodes: Vec<usize>,
    pub(in crate::runtime) aspect_fit_nodes: Vec<usize>,
    pub(in crate::runtime) has_trailing: bool,
    pub(in crate::runtime) indexed: bool,
    #[cfg(test)]
    pub(in crate::runtime) force_full_scan: bool,
}

impl LiveSizeScratch {
    /// Clears per-pass contents while keeping allocated capacity warm across consecutive drag frames.
    #[inline]
    pub(in crate::runtime) fn clear(&mut self) {
        self.prev.clear();
        self.text_nodes.clear();
        self.aspect_fit_nodes.clear();
        self.has_trailing = false;
        self.indexed = false;
    }

    #[inline]
    fn collect_indices(&self) -> bool {
        #[cfg(test)]
        {
            !self.force_full_scan
        }
        #[cfg(not(test))]
        {
            true
        }
    }

    /// Snapshots `(local, inset)` for `nodes` and simultaneously collects present text and
    /// `aspect_fit` node indices in ascending tree order.
    pub(super) fn snapshot(&mut self, nodes: &[Node]) {
        self.clear();
        self.prev.reserve(nodes.len());
        let collect = self.collect_indices();
        for (i, n) in nodes.iter().enumerate() {
            self.prev.push((n.local, n.inset));
            if collect {
                if let Some(spec) = n.text_spec() {
                    self.text_nodes.push(i);
                    if spec.cold.trailing_last_line.is_some() {
                        self.has_trailing = true;
                    }
                }
                if n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.aspect_fit.is_some()) {
                    self.aspect_fit_nodes.push(i);
                }
            }
        }
        self.indexed = collect;
    }

    /// Snapshots `(local, inset)` for a contiguous subtree slice `nodes[subroot..sub_end]` and
    /// collects present text indices (as full-tree indices `subroot + offset`) in ascending order.
    pub(super) fn snapshot_subtree(&mut self, slice: &[Node], subroot: usize) {
        self.clear();
        self.prev.reserve(slice.len());
        let collect = self.collect_indices();
        for (offset, n) in slice.iter().enumerate() {
            self.prev.push((n.local, n.inset));
            if collect && let Some(spec) = n.text_spec() {
                self.text_nodes.push(subroot + offset);
                if spec.cold.trailing_last_line.is_some() {
                    self.has_trailing = true;
                }
            }
        }
        self.indexed = collect;
    }

    /// Whether the collected index lists match `nodes`, falling back to full-tree scans on any
    /// membership length mismatch (or when `force_full_scan` is enabled in tests).
    #[inline]
    pub(super) fn can_use_indices(&self, nodes: &[Node]) -> bool {
        self.collect_indices()
            && self.indexed
            && self.prev.len() == nodes.len()
            && self.text_nodes.last().is_none_or(|&i| i < nodes.len())
            && self.aspect_fit_nodes.last().is_none_or(|&i| i < nodes.len())
    }

    /// Clears and shrinks scratch buffers to bounded floors during rest and periodic trim.
    pub(in crate::runtime) fn rest(&mut self) {
        self.has_trailing = false;
        self.indexed = false;
        crate::runtime::rest::shrink_clear(&mut self.prev, 64);
        crate::runtime::rest::shrink_clear(&mut self.text_nodes, 64);
        crate::runtime::rest::shrink_clear(&mut self.aspect_fit_nodes, 16);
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

pub(super) fn reset_aspect_fit_nodes(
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

pub(super) fn mark_stale_text_dirty(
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

pub(super) fn mark_all_text_dirty(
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

pub(super) fn fit_aspect_fit_nodes(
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
pub(super) fn relayout_text_nodes(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    prev: &[(MRect, [f32; 4])],
    text_nodes: Option<&[usize]>,
    cur_epoch: u64,
    scale: f32,
) {
    if let Some(indices) = text_nodes {
        for &i in indices {
            if nodes[i].has_text() {
                let (old_local, old_inset) = prev.get(i).copied().unwrap_or((MRect::ZERO, [0.0; 4]));
                super::reflow::relayout_text_node(taffy, text, nodes, i, old_local, old_inset, cur_epoch, scale);
            }
        }
    } else {
        for i in 0..nodes.len() {
            if nodes[i].has_text() {
                let (old_local, old_inset) = prev.get(i).copied().unwrap_or((MRect::ZERO, [0.0; 4]));
                super::reflow::relayout_text_node(taffy, text, nodes, i, old_local, old_inset, cur_epoch, scale);
            }
        }
    }
}

/// Resets `aspect_fit` nodes and marks text nodes dirty for a font-epoch retry pass, merging the
/// sorted index lists in ascending tree order (running `aspect_fit` before `text` on any node
/// that has both) so call order matches a full `0..nodes.len()` walk identically.
pub(super) fn reset_aspect_fit_and_mark_text_dirty(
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
