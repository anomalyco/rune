//! Fail-closed offscreen row culling & deferred text layout for non-virtualized vertical scroll
//! containers holding definite-height rows.
//!
//! When a vertical `.scroll(..)` container (or its direct single full-width vertical `col()`
//! wrapper) holds `>= MIN_SCROLL_CULL_ROWS` direct children whose heights are explicit definite
//! pixel lengths (`Length(h)`), rows strictly outside `[scroll_y - overscan, scroll_y + vp_h + overscan]`
//! skip interior Taffy child recursion and Parley text shaping while retaining bit-exact outer
//! `(x, y, w, h)` geometry, scroll extent, scrollbar thumb, `scroll_to_y`, `scroll_into_view`,
//! `Cx::drawn_rect`, and hit-testing. Whenever scroll moves near an unmaterialized boundary,
//! [`RuntimeCore::materialize_eager_scroll_culls`] lays out and shapes newly-entering rows in
//! place BEFORE paint so zero blank frames ever appear, and releases `NodeText::layout`s on rows
//! that scrolled far out of the active window so live heap stays bounded to visible + overscan.

#[doc(hidden)] pub mod cache;
#[doc(hidden)] pub mod eligibility;
#[doc(hidden)] pub mod materialize;

use std::rc::Rc;

use rune_layout::{MIN_SCROLL_CULL_ROWS, ScrollCullTarget};

use super::*;
use crate::el::Flow;
use cache::{
    CachedRows, RowSpan, collect_external_targets, ensure_row_text_shapes,
    merge_scroll_request_pins, resolve_list_rows, subtree_end_reused,
};
use eligibility::{
    PinContext, inset_all_auto, list_style_eligible, margin_non_neg_no_auto,
    node_has_transform_or_motion,
};
use materialize::solve_single_row_subtree;

/// Generous overscan in viewport heights above and below the visible scrollport.
#[doc(hidden)] pub const OVERSCAN_VIEWPORTS: f32 = 1.0;
/// Proactive trigger margin (fraction of viewport height) before reaching the materialized edge.
const TRIGGER_MARGIN_VIEWPORTS: f32 = 0.25;
/// Mandatory overscan materialized unconditionally around the visible scrollport.
#[doc(hidden)] pub const MANDATORY_OVERSCAN_VIEWPORTS: f32 = 0.30;
/// Hysteresis retention margin (viewport heights) before releasing materialized rows.
const RELEASE_VIEWPORTS: f32 = 2.5;

/// Committed offscreen-cull metadata for one active vertical scroll list.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct EagerCullViewport {
    #[doc(hidden)] pub vp_id: NodeId,
    #[doc(hidden)] pub list_id: NodeId,
    #[doc(hidden)] pub list_top: f32,
    #[doc(hidden)] pub viewport_h: f32,
    #[doc(hidden)] pub content_h: f32,
    #[doc(hidden)] pub scroll_y: f32,
    #[doc(hidden)] pub mat_y0: f32,
    #[doc(hidden)] pub mat_y1: f32,
    #[doc(hidden)] pub active_start: u32,
    #[doc(hidden)] pub active_end: u32,
    #[doc(hidden)] pub pinned_bottom: bool,
    #[doc(hidden)] pub has_deferred: bool,
    #[doc(hidden)] pub overscan_incomplete: bool,
    #[doc(hidden)] pub pinned_children: Vec<u32>,
    #[doc(hidden)] pub revealed_rows: Vec<u32>,
    cache: CachedRows,
}

impl EagerCullViewport {
    #[inline]
    #[doc(hidden)] pub fn is_pinned(&self, row_ordinal: u32) -> bool {
        row_ordinal == 0 || self.pinned_children.binary_search(&row_ordinal).is_ok()
    }

    #[inline]
    #[doc(hidden)] pub fn list_idx(&self) -> usize {
        self.cache.list_idx
    }

    #[inline]
    pub(crate) fn list_end(&self) -> usize { self.cache.list_end }

    #[inline]
    fn has_fresh_rows_node(&self, node: Option<&Node>, present_len: usize, list_idx: usize) -> bool {
        self.cache.indices_fresh && self.cache.nodes_len == present_len && self.cache.list_idx == list_idx
            && self.cache.list_end <= present_len
            && node.is_some_and(|n| n.id == self.list_id && n.parent() == self.cache.list_parent)
    }

    /// Whether `self.cache.rows` still matches `nodes[..present_len]` rooted at `list_idx`.
    #[inline] #[doc(hidden)] pub fn has_fresh_rows(&self, nodes: &[Node], present_len: usize, list_idx: usize) -> bool { self.has_fresh_rows_node(nodes.get(list_idx), present_len, list_idx) }

    /// `TreeState` counterpart of [`Self::has_fresh_rows`].
    #[inline] #[doc(hidden)] pub fn has_fresh_rows_tree(&self, tree: &types::TreeState, present_len: usize, list_idx: usize) -> bool { self.has_fresh_rows_node(tree.get_node(list_idx), present_len, list_idx) }

    /// Returns the contiguous unpinned offscreen deferred node range `(start, end)` starting at
    /// `node_idx` (which must be the root of an unpinned offscreen row), or `None` if `node_idx`
    /// is active, pinned, stale after a splice, or outside this viewport's rows.
    #[inline] #[doc(hidden)] pub fn unpinned_offscreen_run_at(&self, nodes: &[Node], node_idx: usize) -> Option<(usize, usize)> {
        (self.has_deferred && self.has_fresh_rows(nodes, nodes.len(), self.cache.list_idx))
            .then(|| self.unpinned_offscreen_run_checked(nodes.get(node_idx), node_idx))?
    }

    /// `TreeState` counterpart of [`Self::unpinned_offscreen_run_at`].
    #[inline] #[doc(hidden)] pub fn unpinned_offscreen_run_at_tree(&self, tree: &types::TreeState, node_idx: usize) -> Option<(usize, usize)> {
        (self.has_deferred && self.has_fresh_rows_tree(tree, tree.live_len(), self.cache.list_idx))
            .then(|| self.unpinned_offscreen_run_checked(tree.get_node(node_idx), node_idx))?
    }

    #[inline]
    fn unpinned_offscreen_run_checked(&self, node: Option<&Node>, node_idx: usize) -> Option<(usize, usize)> {
        if node_idx < self.cache.list_idx + 1 || node_idx >= self.cache.list_end
            || !node.is_some_and(|n| n.parent() == Some(self.cache.list_idx))
        {
            return None;
        }
        let rows = self.cache.rows.as_ref();
        let ord = rows.binary_search_by_key(&(node_idx as u32), |r| r.start).ok()?;
        let ord_u32 = ord as u32;
        if ord == 0
            || (ord_u32 >= self.active_start && ord_u32 < self.active_end)
            || self.pinned_children.binary_search(&ord_u32).is_ok()
            || self.revealed_rows.binary_search(&ord_u32).is_ok()
        {
            return None;
        }
        // Extend across consecutive unpinned, unrevealed offscreen rows up to the active window,
        // the next pinned or revealed row, or the end of the list.
        let stop_ord = if ord_u32 < self.active_start {
            self.active_start as usize
        } else {
            rows.len()
        };
        let next_pin_pos = self.pinned_children.partition_point(|&p| p <= ord_u32);
        let pin_stop = self
            .pinned_children
            .get(next_pin_pos)
            .map_or(stop_ord, |&p| (p as usize).min(stop_ord));
        let next_rev_pos = self.revealed_rows.partition_point(|&r| r <= ord_u32);
        let rev_stop = self
            .revealed_rows
            .get(next_rev_pos)
            .map_or(pin_stop, |&r| (r as usize).min(pin_stop));
        let end_ord = rev_stop.min(rows.len());
        if end_ord <= ord {
            return None;
        }
        Some((rows[ord].start as usize, rows[end_ord - 1].end as usize))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn rows_ptr(&self) -> usize {
        self.cache.rows.as_ptr() as usize
    }

    /// Whether scrolling to `cur_scroll_y` at viewport height `cur_vp_h` approaches or crosses
    /// an unmaterialized edge of `[mat_y0, mat_y1]`.
    #[inline]
    #[doc(hidden)] pub fn needs_materialize(&self, cur_scroll_y: f32, cur_vp_h: f32) -> bool {
        if !self.has_deferred
            || !cur_scroll_y.is_finite()
            || !cur_vp_h.is_finite()
            || cur_vp_h <= 0.0
        {
            return false;
        }
        if self.overscan_incomplete {
            return true;
        }
        let trigger = cur_vp_h * TRIGGER_MARGIN_VIEWPORTS;
        let vis_y0 = (cur_scroll_y - self.list_top).max(0.0);
        let vis_y1 = (cur_scroll_y + cur_vp_h - self.list_top).min(self.content_h);
        let top_short = self.mat_y0 > 0.0 && vis_y0 < self.mat_y0 + trigger;
        let bot_short = self.mat_y1 < self.content_h && vis_y1 > self.mat_y1 - trigger;
        top_short || bot_short
    }
}

/// Owned by [`CommitState`]; tracks all currently active culled eager scroll viewports.
#[derive(Default)]
#[doc(hidden)] pub struct EagerScrollCullState {
    #[doc(hidden)] pub viewports: Vec<EagerCullViewport>,
    #[doc(hidden)] pub release_gen: u64,
    mutation_gen: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub disable_for_test: bool,
}

impl EagerScrollCullState {
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.viewports.is_empty()
    }

    /// Monotonic generation bumped on every mutation to active cull entries, row defer flags,
    /// or materialized row geometry.
    #[inline]
    #[doc(hidden)] pub fn mutation_gen(&self) -> u64 {
        self.mutation_gen
    }

    #[inline]
    pub(crate) fn bump_mutation_gen(&mut self) {
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
    }

    #[inline]
    #[doc(hidden)] pub fn disabled(&self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.disable_for_test
        }
        #[cfg(not(any(test, feature = "test-helpers")))]
        {
            false
        }
    }

    #[inline]
    #[doc(hidden)] pub fn viewports(&self) -> &[EagerCullViewport] {
        &self.viewports
    }

    #[inline]
    #[doc(hidden)] pub fn viewports_mut(&mut self) -> &mut [EagerCullViewport] {
        if !self.viewports.is_empty() {
            self.bump_mutation_gen();
        }
        &mut self.viewports
    }

    #[inline]
    #[doc(hidden)] pub fn set(&mut self, viewports: Vec<EagerCullViewport>) {
        if !self.viewports.is_empty() || !viewports.is_empty() {
            self.bump_mutation_gen();
        }
        self.viewports = viewports;
    }

    #[inline]
    #[doc(hidden)] pub fn shrink(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.viewports, 4);
    }

    #[inline]
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        self.viewports.capacity() * std::mem::size_of::<EagerCullViewport>()
            + self
                .viewports
                .iter()
                .map(|v| {
                    (v.pinned_children.capacity() + v.revealed_rows.capacity())
                        * std::mem::size_of::<u32>()
                        + v.cache.estimated_bytes()
                })
                .sum::<usize>()
    }

    #[inline]
    #[doc(hidden)] pub fn has_incomplete_overscan(&self) -> bool {
        self.viewports.iter().any(|v| v.has_deferred && v.overscan_incomplete)
    }

    /// Whether `vp_id` has deferred offscreen rows that would be uncovered at `scroll_y`.
    #[inline]
    #[doc(hidden)] pub fn needs_materialize_at(&self, vp_id: NodeId, scroll_y: f32) -> bool {
        self.viewports
            .iter()
            .find(|v| v.vp_id == vp_id)
            .is_some_and(|v| v.needs_materialize(scroll_y, v.viewport_h))
    }

    /// Drops entries whose viewport or list node left `node_index` after a remount or splice, and
    /// invalidates cached row-span indices on surviving entries whenever an isolated splice alters
    /// node count or shifts `vp_idx`/`list_idx`/`list_parent` (even when total `present_len` is
    /// unchanged because equal node counts were removed before and added after the list).
    #[doc(hidden)] pub fn prune_for_nodes(
        &mut self,
        node_index: &NodeIndex,
        nodes: &[Node],
        present_len: usize,
    ) {
        let mut changed = false;
        self.viewports.retain_mut(|v| {
            let Some(&vp_idx) = node_index.get(&v.vp_id).filter(|&&i| i < present_len) else {
                changed = true;
                return false;
            };
            let Some(&list_idx) = node_index.get(&v.list_id).filter(|&&i| i < present_len) else {
                changed = true;
                return false;
            };
            if v.cache.nodes_len != present_len
                || v.cache.vp_idx != vp_idx
                || v.cache.list_idx != list_idx
                || v.cache.list_end > present_len
                || v.cache.has_nested_virtual
                || nodes.get(list_idx).is_none_or(|n| n.parent() != v.cache.list_parent)
            {
                changed |= std::mem::take(&mut v.cache.indices_fresh);
            }
            true
        });
        if changed {
            self.bump_mutation_gen();
        }
    }
}

struct PlannedList {
    vp_idx: usize,
    list_idx: usize,
    list_end: usize,
    list_parent: Option<usize>,
    list_id: NodeId,
    list_align: AlignItems,
    web_focus: bool,
    has_external_targets: bool,
    has_nested_virtual: bool,
    row_ids_hash: u64,
    #[doc(hidden)] pub scroll_y: f32,
    pinned_bottom: bool,
    rows: Rc<[RowSpan]>,
    static_pinned: Rc<[u32]>,
    pinned_children: Vec<u32>,
}

impl PlannedList {
    #[allow(clippy::too_many_arguments)]
    fn to_viewport(
        &self,
        nodes_len: usize,
        vp_id: NodeId,
        list_id: NodeId,
        list_top: f32,
        viewport_h: f32,
        content_h: f32,
        scroll_y: f32,
        mat_y0: f32,
        mat_y1: f32,
        active_start: u32,
        active_end: u32,
    ) -> EagerCullViewport {
        EagerCullViewport {
            vp_id, list_id, list_top, viewport_h, content_h, scroll_y, mat_y0, mat_y1,
            active_start, active_end,
            pinned_bottom: self.pinned_bottom,
            has_deferred: true,
            overscan_incomplete: false,
            pinned_children: self.pinned_children.clone(),
            revealed_rows: Vec::new(),
            cache: CachedRows {
                nodes_len,
                vp_idx: self.vp_idx, list_idx: self.list_idx, list_end: self.list_end,
                list_parent: self.list_parent, list_align: self.list_align,
                web_focus: self.web_focus, has_external_targets: self.has_external_targets,
                has_nested_virtual: self.has_nested_virtual, indices_fresh: true,
                row_ids_hash: self.row_ids_hash,
                rows: Rc::clone(&self.rows),
                static_pinned: Rc::clone(&self.static_pinned),
            },
        }
    }
}

/// Pre-solve culling plan prepared from `nodes` and installed onto `taffy`.
#[derive(Default)]
#[doc(hidden)] pub struct CullPlan {
    lists: Vec<PlannedList>,
}

impl CullPlan {
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.lists.is_empty()
    }
}

#[inline]
#[doc(hidden)] pub fn subtree_end(nodes: &[Node], root: usize) -> usize {
    let mut end = root + 1;
    while end < nodes.len() && nodes[end].parent().is_some_and(|p| p >= root) {
        end += 1;
    }
    end
}

#[inline]
fn taffy_ancestors(nodes: &[Node], parent: Option<usize>) -> impl Iterator<Item = SlotId> + '_ {
    std::iter::successors(parent, |&p| nodes[p].parent()).map(|p| nodes[p].taffy)
}

#[inline]
fn resolve_node_id(n: &Node, path_ids: &HashMap<types::NodePath, NodeId>) -> Option<NodeId> {
    if n.id != NodeId(0) {
        Some(n.id)
    } else {
        path_ids.get(n.path.as_str()).copied()
    }
}

/// Discovers eligible definite-height vertical scroll lists, repairs Taffy cache coherence for
/// previously-culled lists that changed window or became ineligible, and installs
/// [`ScrollCullTarget`]s onto `taffy` before layout solves.
#[doc(hidden)] pub fn prepare_cull_plan(
    m: &mut Measurement<'_>,
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    reused: &[memo_reuse::ReusedSpan],
) -> CullPlan {
    let mut plan = CullPlan::default();
    let eligible_globally = taffy.supports_subtree_layout()
        && !m.a11y_active
        && !m.selection_active
        && !m.content_sizing.fits_any()
        && !m.eager_scroll_cull_disabled
        && nodes.len() >= MIN_SCROLL_CULL_ROWS;

    if eligible_globally {
        let external_targets =
            collect_external_targets(nodes, m.prev_eager_culls, reused, m.nodes.len());
        let pin_ctx = PinContext {
            focused: m.focused,
            web_focus: m.defaults.web_focus,
            layout_reads: &m.layout_reads,
            external_targets: &external_targets,
        };

        let mut taffy_targets = Vec::new();
        let mut i = 0usize;
        while i < nodes.len() {
            let vp = &nodes[i];
            if vp.scroll.is_none()
                || !vp.scroll_axes.y()
                || vp.scroll_axes.x()
                || vp.hidden()
                || vp.virtual_list()
                || vp.virtual_items()
                || vp.flow() != Flow::Ltr
                || vp.growth.is_some()
                || vp.scroll_snap.is_some()
                || vp.stick_bottom_stop.is_some()
            {
                i += 1;
                continue;
            }
            if m.retained.is_active()
                && (m.retained.enclosing_id(vp.path.as_str()).is_some()
                    || m.retained.has_at(vp.path.as_str())
                    || m.retained.has_under(vp.path.as_str())
                    || m.retained.has_staged_under(vp.path.as_str()))
            {
                i += 1;
                continue;
            }
            let vp_end = subtree_end_reused(nodes, i, reused);
            if vp_end - i < MIN_SCROLL_CULL_ROWS || !list_style_eligible(taffy.style(vp.taffy)) {
                i += 1;
                continue;
            }

            // In preorder DFS, `i + 1` is always the first direct child of `i` when `vp_end > i + 1`;
            // if its subtree reaches `vp_end`, `i` has exactly one direct child and `list_end == vp_end`.
            let (list_idx, list_end) = if i + 1 < vp_end && nodes[i + 1].parent() == Some(i) {
                let c = i + 1;
                let c_end = subtree_end_reused(nodes, c, reused);
                if c_end == vp_end {
                    let cn = &nodes[c];
                    let cst = taffy.style(cn.taffy);
                    let wrapper_ok = !cn.hidden()
                        && !cn.virtual_list()
                        && !cn.virtual_items()
                        && cn.scroll.is_none()
                        && cn.growth.is_none()
                        && cn.above.is_none()
                        && cn.sticky.is_none()
                        && cn.flow() == Flow::Ltr
                        && cn.in_flow()
                        && !node_has_transform_or_motion(cn)
                        && list_style_eligible(cst)
                        && matches!(cst.position(), Position::Static | Position::Relative)
                        && (cst.position() != Position::Relative || inset_all_auto(cst.inset()))
                        && margin_non_neg_no_auto(cst.margin());
                    if !wrapper_ok {
                        i += 1;
                        continue;
                    }
                    (c, c_end)
                } else {
                    (i, vp_end)
                }
            } else {
                i += 1;
                continue;
            };

            let list_align = taffy.style(nodes[list_idx].taffy).align_items();
            let vp_id = resolve_node_id(&nodes[i], m.path_ids).unwrap_or(NodeId(0));
            let list_id = resolve_node_id(&nodes[list_idx], m.path_ids).unwrap_or(NodeId(0));
            let prev = (vp_id != NodeId(0) && list_id != NodeId(0))
                .then(|| {
                    m.prev_eager_culls
                        .iter()
                        .find(|p| p.vp_id == vp_id && p.list_id == list_id)
                })
                .flatten();
            let Some(resolved) = resolve_list_rows(
                nodes,
                taffy,
                list_idx,
                list_end,
                list_align,
                &pin_ctx,
                prev,
                reused,
            ) else {
                i += 1;
                continue;
            };
            let rows = resolved.rows;
            let static_pinned = resolved.static_pinned;
            let mut pinned_children = resolved.pinned_children;
            if m.scroll_requests.owns(vp.path.as_str()) {
                merge_scroll_request_pins(nodes, list_idx, &rows, vp.path.as_str(), m.scroll_requests, &mut pinned_children);
            }

            let vp_spec = nodes[i].scroll.unwrap_or_default();
            let scroll_st = (vp_id != NodeId(0))
                .then(|| m.scrolls.get(&vp_id))
                .flatten();
            let pinned_bottom = vp_spec.stick_bottom && scroll_st.is_none_or(|s| s.pinned());
            let scroll_y = scroll_st.map_or(0.0, |s| s.offset.max(0.0) as f32);

            let list_slot = nodes[list_idx].taffy;
            let needs_dirty = if let Some(p) = prev {
                (scroll_y - p.scroll_y).abs() > 1e-3
                    || p.needs_materialize(scroll_y, p.viewport_h)
                    || p.pinned_bottom != pinned_bottom
                    || p.pinned_children != pinned_children
            } else {
                rows.iter().any(|r| {
                    !taffy.has_cached_layout(nodes[r.start as usize].taffy)
                        || nodes[(r.start as usize + 1)..(r.end as usize)]
                            .iter()
                            .any(Node::deferred_offscreen)
                })
            };
            if needs_dirty && taffy.has_cached_layout(list_slot) {
                taffy.mark_dirty_and_ancestors(
                    list_slot,
                    taffy_ancestors(nodes, nodes[list_idx].parent()),
                );
            }

            taffy_targets.push(ScrollCullTarget::new(
                list_slot,
                nodes[i].taffy,
                scroll_y,
                OVERSCAN_VIEWPORTS,
                pinned_bottom,
                pinned_children.clone(),
            ));
            plan.lists.push(PlannedList {
                vp_idx: i,
                list_idx,
                list_end,
                list_parent: nodes[list_idx].parent(),
                list_id,
                list_align,
                web_focus: m.defaults.web_focus,
                has_external_targets: resolved.has_external_targets,
                has_nested_virtual: resolved.has_nested_virtual,
                row_ids_hash: resolved.row_ids_hash,
                scroll_y,
                pinned_bottom,
                rows,
                static_pinned,
                pinned_children,
            });
            i = vp_end;
        }
        if !taffy_targets.is_empty() {
            taffy.set_scroll_cull_targets(taffy_targets);
        }
    }

    if !m.prev_eager_culls.is_empty() {
        let mut changed = false;
        for prev in m.prev_eager_culls {
            if !prev.has_deferred
                || plan
                    .lists
                    .iter()
                    .any(|p| p.list_id == prev.list_id && p.list_id != NodeId(0))
            {
                continue;
            }
            if let Some(list_idx) = nodes
                .iter()
                .position(|n| resolve_node_id(n, m.path_ids) == Some(prev.list_id))
            {
                let end = subtree_end(nodes, list_idx);
                for n in &mut nodes[list_idx..end] {
                    set_deferred_tracked(n, false, &mut changed);
                    taffy.clear_slot_cache(n.taffy);
                }
                ensure_row_text_shapes(nodes, list_idx, end, m.env.scale);
                taffy.mark_dirty_and_ancestors(
                    nodes[list_idx].taffy,
                    taffy_ancestors(nodes, nodes[list_idx].parent()),
                );
            }
        }
        if !eligible_globally {
            for n in nodes.iter_mut() {
                if n.deferred_offscreen() {
                    n.set_deferred_offscreen(false);
                    changed = true;
                    taffy.clear_slot_cache(n.taffy);
                }
            }
            ensure_row_text_shapes(nodes, 0, nodes.len(), m.env.scale);
        }
        if changed {
            m.memo_reuse.defer_flag_gen = m.memo_reuse.defer_flag_gen.wrapping_add(1);
        }
    }

    plan
}

#[inline(always)]
fn row_already_deferred_fast(
    taffy: &LayoutEngine,
    nodes: &[Node],
    start: usize,
    end: usize,
) -> bool {
    if nodes[start].repainted() || taffy.has_cached_layout(nodes[start].taffy) {
        return false;
    }
    if start + 1 >= end {
        return true;
    }
    let first = &nodes[start + 1];
    if !first.deferred_offscreen() || taffy.has_cached_layout(first.taffy) {
        return false;
    }
    #[cfg(debug_assertions)]
    for n in &nodes[(start + 1)..end] {
        debug_assert!(
            n.deferred_offscreen()
                && !taffy.has_cached_layout(n.taffy)
                && n.text_layout().is_none(),
            "non-repainted deferred offscreen row invariant broken"
        );
    }
    true
}

#[inline(always)]
fn set_deferred_tracked(n: &mut Node, on: bool, changed: &mut bool) {
    if n.deferred_offscreen() != on {
        n.set_deferred_offscreen(on);
        *changed = true;
    }
}

#[inline(always)]
#[doc(hidden)] pub fn defer_offscreen_row(taffy: &mut LayoutEngine, nodes: &mut [Node], text: &mut TextSystem, start: usize, end: usize) -> bool {
    let already_deferred = !taffy.has_cached_layout(nodes[start].taffy)
        && nodes[(start + 1)..end].iter().all(|n| {
            n.deferred_offscreen()
                && !taffy.has_cached_layout(n.taffy)
                && n.text_layout().is_none()
        });
    if already_deferred {
        return false;
    }
    for n in &nodes[start..end] {
        taffy.clear_slot_cache(n.taffy);
    }
    let text_epoch = text.text_epoch();
    let mut changed = false;
    for n in &mut nodes[(start + 1)..end] {
        set_deferred_tracked(n, true, &mut changed);
        if n.text_layout().is_some() {
            let fresh_epoch = n.text_epoch() == text_epoch;
            if let Some(laid) = n.take_text_layout()
                && fresh_epoch
            {
                text.park_culled_layout(laid);
            }
            n.set_elided(None);
            changed = true;
        }
    }
    changed
}

/// Applies `DEFERRED_OFFSCREEN` flags and releases offscreen `NodeText::layout`s after Taffy
/// layout finishes, returning the committed [`EagerCullViewport`] descriptors.
#[doc(hidden)] pub fn mark_deferred_rows(
    m: &mut Measurement<'_>,
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    text: &mut TextSystem,
    scale: f32,
    plan: &CullPlan,
) -> Vec<EagerCullViewport> {
    if plan.is_empty() {
        return Vec::new();
    }
    let mut results = cache::take_cull_results();
    results.extend(taffy.scroll_cull_targets().iter().map(|t| t.result));
    let mut out = Vec::new();
    let mut changed = false;

    for (pl, &target_result) in plan.lists.iter().zip(results.iter()) {
        let vp_id = if nodes[pl.vp_idx].id != NodeId(0) {
            nodes[pl.vp_idx].id
        } else {
            m.node_id(&nodes[pl.vp_idx].path)
        };
        let list_id = if nodes[pl.list_idx].id != NodeId(0) {
            nodes[pl.list_idx].id
        } else {
            m.node_id(&nodes[pl.list_idx].path)
        };
        nodes[pl.vp_idx].id = vp_id;
        nodes[pl.list_idx].id = list_id;

        if let Some(res) = target_result {
            if res.culled_count == 0 {
                for row in pl.rows.iter() {
                    let (s, e) = (row.start as usize, row.end as usize);
                    for n in &mut nodes[s..e] {
                        set_deferred_tracked(n, false, &mut changed);
                    }
                    ensure_row_text_shapes(nodes, s, e, scale);
                }
                continue;
            }
            for (k, row) in pl.rows.iter().enumerate() {
                let active = (k >= res.active_start as usize && k < res.active_end as usize)
                    || k == 0
                    || pl.pinned_children.binary_search(&(k as u32)).is_ok();
                let start = row.start as usize;
                let end = row.end as usize;
                set_deferred_tracked(&mut nodes[start], false, &mut changed);
                if active {
                    for n in &mut nodes[(start + 1)..end] {
                        set_deferred_tracked(n, false, &mut changed);
                    }
                    ensure_row_text_shapes(nodes, start, end, scale);
                } else if !row_already_deferred_fast(taffy, nodes, start, end) {
                    changed |= defer_offscreen_row(taffy, nodes, text, start, end);
                }
            }
            out.push(pl.to_viewport(
                nodes.len(), vp_id, list_id, res.list_top, res.viewport_h, res.content_h,
                res.scroll_y, res.mat_y0, res.mat_y1, res.active_start, res.active_end,
            ));
            continue;
        }

        // Taffy cache hit on `list_slot`: verify every active row actually has solved layout
        // caches (freshly flattened nodes start with empty flags!) and defer offscreen rows.
        let vp_bl = taffy.box_layout(nodes[pl.vp_idx].taffy);
        let list_bl = taffy.box_layout(nodes[pl.list_idx].taffy);
        let vp_h = vp_bl.h;
        if !vp_h.is_finite() || vp_h <= 0.0 {
            for row in pl.rows.iter() {
                let (s, e) = (row.start as usize, row.end as usize);
                for n in &mut nodes[s..e] {
                    set_deferred_tracked(n, false, &mut changed);
                }
                ensure_row_text_shapes(nodes, s, e, scale);
            }
            continue;
        }
        let list_top = if pl.list_idx == pl.vp_idx {
            0.0
        } else {
            list_bl.y
        };
        let bottom_inset = if pl.list_idx == pl.vp_idx {
            vp_bl.inset[3]
        } else {
            list_bl.inset[3]
        };
        let last_row_end = pl.rows.last().map_or(0.0, |r| {
            let b = taffy.box_layout(nodes[r.start as usize].taffy);
            b.y + b.h + bottom_inset
        });
        let content_h = if pl.list_idx == pl.vp_idx {
            last_row_end
        } else {
            list_bl.h.max(last_row_end)
        };
        let eff_scroll_y = if pl.pinned_bottom {
            (list_top + content_h - vp_h).max(0.0)
        } else {
            pl.scroll_y.max(0.0)
        };
        let overscan = vp_h * OVERSCAN_VIEWPORTS;
        let mat_y0 = (eff_scroll_y - overscan - list_top).max(0.0);
        let mat_y1 = (eff_scroll_y + vp_h + overscan - list_top).max(0.0);
        let mut any_deferred = false;
        let mut active_start = pl.rows.len() as u32;
        let mut active_end = 0u32;

        for (k, row) in pl.rows.iter().enumerate() {
            let start = row.start as usize;
            let end = row.end as usize;
            let rbl = taffy.box_layout(nodes[start].taffy);
            let in_window = (rbl.y + rbl.h) >= mat_y0 && rbl.y <= mat_y1;
            if in_window {
                active_start = active_start.min(k as u32);
                active_end = active_end.max((k + 1) as u32);
            }
            let active =
                in_window || k == 0 || pl.pinned_children.binary_search(&(k as u32)).is_ok();
            set_deferred_tracked(&mut nodes[start], false, &mut changed);
            if active {
                ensure_row_text_shapes(nodes, start, end, scale);
                let needs_solve = !taffy.has_cached_layout(nodes[start].taffy)
                    || nodes[(start + 1)..end]
                        .iter()
                        .any(|n| n.deferred_offscreen() || !taffy.has_cached_layout(n.taffy));
                if needs_solve {
                    solve_single_row_subtree(taffy, nodes, m.tables, text, scale, start, end);
                }
                for n in &mut nodes[(start + 1)..end] {
                    set_deferred_tracked(n, false, &mut changed);
                }
            } else {
                any_deferred = true;
                if !row_already_deferred_fast(taffy, nodes, start, end) {
                    changed |= defer_offscreen_row(taffy, nodes, text, start, end);
                }
            }
        }
        if any_deferred {
            out.push(pl.to_viewport(
                nodes.len(), vp_id, list_id, list_top, vp_h, content_h,
                eff_scroll_y, mat_y0, mat_y1, active_start, active_end,
            ));
        }
    }

    if changed {
        m.memo_reuse.defer_flag_gen = m.memo_reuse.defer_flag_gen.wrapping_add(1);
    }
    out
}
