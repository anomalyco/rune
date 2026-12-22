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
    CachedRows, RowSpan, collect_external_targets, ensure_node_text_shape, ensure_row_text_shapes,
    find_row_ordinal, first_present_child, merge_scroll_request_pins, next_present_in_subtree,
    resolve_list_rows,
};
use eligibility::{PinContext, list_style_eligible, wrapper_style_eligible};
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
    #[inline] #[doc(hidden)] pub fn is_pinned(&self, row_ordinal: u32) -> bool {
        row_ordinal == 0 || self.pinned_children.binary_search(&row_ordinal).is_ok()
    }

    #[inline(always)] #[doc(hidden)] pub fn list_idx(&self) -> usize { self.cache.list_idx }

    /// Amortized `O(1)` membership check matching `unpinned_offscreen_row_ordinals_at(tree, row_slot).is_some()`
    /// when the caller has already verified `self.has_deferred && self.has_fresh_rows_tree(tree, self.list_idx())`,
    /// `tree.is_present(row_slot)`, and `tree.parent_of(row_slot) == Some(self.list_idx())`.
    #[inline]
    pub(crate) fn is_unpinned_offscreen_row_with_cursor(
        &self,
        row_slot: usize,
        cursor: &mut usize,
        cached_run: &mut (usize, usize),
    ) -> bool {
        let Ok(target) = u32::try_from(row_slot) else { return false };
        let rows = self.cache.rows.as_ref();
        let ord = if self.cache.rows_slot_sorted {
            let c = *cursor;
            if c < rows.len() && rows[c].row_slot == target {
                *cursor = c + 1;
                c
            } else if c + 1 < rows.len() && rows[c + 1].row_slot == target {
                *cursor = c + 2;
                c + 1
            } else {
                match rows.binary_search_by_key(&target, |r| r.row_slot) {
                    Ok(i) => { *cursor = i + 1; i }
                    Err(i) => { *cursor = i; return false; }
                }
            }
        } else {
            let Some(i) = rows.iter().position(|r| r.row_slot == target) else { return false };
            i
        };
        if ord >= cached_run.0 && ord < cached_run.1 {
            return true;
        }
        let ord_u32 = ord as u32;
        if ord == 0
            || (ord_u32 >= self.active_start && ord_u32 < self.active_end)
            || self.pinned_children.binary_search(&ord_u32).is_ok()
            || self.revealed_rows.binary_search(&ord_u32).is_ok()
        {
            return false;
        }
        let stop_ord = if ord_u32 < self.active_start { self.active_start as usize } else { rows.len() };
        let pin_stop = self.pinned_children
            .get(self.pinned_children.partition_point(|&p| p <= ord_u32))
            .map_or(stop_ord, |&p| (p as usize).min(stop_ord));
        let rev_stop = self.revealed_rows
            .get(self.revealed_rows.partition_point(|&r| r <= ord_u32))
            .map_or(pin_stop, |&r| (r as usize).min(pin_stop));
        let end_ord = rev_stop.min(rows.len());
        if end_ord > ord {
            *cached_run = (ord, end_ord);
            true
        } else {
            false
        }
    }

    /// Whether `self.cache.rows` still matches `tree`'s present nodes rooted at `list_idx`.
    #[inline]
    #[doc(hidden)] pub fn has_fresh_rows_tree(&self, tree: &types::TreeState, list_idx: usize) -> bool {
        self.cache.indices_fresh
            && self.cache.slot_cap == tree.slot_cap()
            && self.cache.present_count == tree.present_count()
            && self.cache.row_count == self.cache.rows.len()
            && self.cache.list_idx == list_idx
            && tree.is_present(list_idx)
            && {
                let n = tree.node(list_idx);
                n.id == self.list_id && n.parent() == self.cache.list_parent
            }
    }

    /// Returns the half-open row-ordinal range `(start_ord, end_ord)` of consecutive unpinned,
    /// unrevealed offscreen rows starting at `row_slot`, valid for both dense and sparse slots.
    #[inline]
    #[doc(hidden)] pub fn unpinned_offscreen_row_ordinals_at(
        &self, tree: &types::TreeState, row_slot: usize,
    ) -> Option<(usize, usize)> {
        if !self.has_deferred
            || !self.has_fresh_rows_tree(tree, self.cache.list_idx)
            || !tree.is_present(row_slot)
            || tree.parent_of(row_slot) != Some(self.cache.list_idx)
        {
            return None;
        }
        let target = u32::try_from(row_slot).ok()?;
        let rows = self.cache.rows.as_ref();
        let ord = find_row_ordinal(rows, self.cache.rows_slot_sorted, target)?;
        let ord_u32 = ord as u32;
        if ord == 0
            || (ord_u32 >= self.active_start && ord_u32 < self.active_end)
            || self.pinned_children.binary_search(&ord_u32).is_ok()
            || self.revealed_rows.binary_search(&ord_u32).is_ok()
        {
            return None;
        }
        let stop_ord = if ord_u32 < self.active_start { self.active_start as usize } else { rows.len() };
        let pin_stop = self.pinned_children
            .get(self.pinned_children.partition_point(|&p| p <= ord_u32))
            .map_or(stop_ord, |&p| (p as usize).min(stop_ord));
        let rev_stop = self.revealed_rows
            .get(self.revealed_rows.partition_point(|&r| r <= ord_u32))
            .map_or(pin_stop, |&r| (r as usize).min(pin_stop));
        let end_ord = rev_stop.min(rows.len());
        (end_ord > ord).then_some((ord, end_ord))
    }

    /// Returns the contiguous unpinned offscreen deferred node-slot range `(start, end)` starting
    /// at `node_idx` when this viewport's cached list subtree occupies contiguous pre-order slots,
    /// or `None` if active, pinned, revealed, stale, sparse/non-contiguous, or outside this list.
    #[inline]
    #[doc(hidden)] pub fn unpinned_offscreen_run_at_tree(
        &self, tree: &types::TreeState, node_idx: usize,
    ) -> Option<(usize, usize)> {
        if !self.cache.dense_preorder || !tree.topo_is_synced() {
            return None;
        }
        let (ord, end_ord) = self.unpinned_offscreen_row_ordinals_at(tree, node_idx)?;
        let rows = self.cache.rows.as_ref();
        let start = rows[ord].row_slot as usize;
        let last = rows[end_ord - 1].row_slot as usize;
        let end = types::topo::rightmost_present_pub(tree.slots_slice(), tree.topo(), last) + 1;
        (end > start && end <= tree.slot_cap()).then_some((start, end))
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
        if !self.has_deferred || !cur_scroll_y.is_finite() || !cur_vp_h.is_finite() || cur_vp_h <= 0.0 {
            return false;
        }
        if self.overscan_incomplete { return true; }
        let trigger = cur_vp_h * TRIGGER_MARGIN_VIEWPORTS;
        let vis_y0 = (cur_scroll_y - self.list_top).max(0.0);
        let vis_y1 = (cur_scroll_y + cur_vp_h - self.list_top).min(self.content_h);
        (self.mat_y0 > 0.0 && vis_y0 < self.mat_y0 + trigger)
            || (self.mat_y1 < self.content_h && vis_y1 > self.mat_y1 - trigger)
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
    #[inline] #[doc(hidden)] pub fn is_empty(&self) -> bool { self.viewports.is_empty() }

    /// Monotonic generation bumped on every mutation to active cull entries, row defer flags,
    /// or materialized row geometry.
    #[inline] #[doc(hidden)] pub fn mutation_gen(&self) -> u64 { self.mutation_gen }
    #[inline] pub(crate) fn bump_mutation_gen(&mut self) { self.mutation_gen = self.mutation_gen.wrapping_add(1); }

    #[inline] #[doc(hidden)] pub fn disabled(&self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))] { self.disable_for_test }
        #[cfg(not(any(test, feature = "test-helpers")))] { false }
    }

    #[inline] #[doc(hidden)] pub fn viewports(&self) -> &[EagerCullViewport] { &self.viewports }
    #[inline] #[doc(hidden)] pub fn viewports_mut(&mut self) -> &mut [EagerCullViewport] {
        if !self.viewports.is_empty() { self.bump_mutation_gen(); }
        &mut self.viewports
    }
    #[inline] #[doc(hidden)] pub fn set(&mut self, viewports: Vec<EagerCullViewport>) {
        if !self.viewports.is_empty() || !viewports.is_empty() { self.bump_mutation_gen(); }
        self.viewports = viewports;
    }
    #[inline] #[doc(hidden)] pub fn shrink(&mut self) { crate::runtime::rest::shrink_vec(&mut self.viewports, 4); }

    #[inline]
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        self.viewports.capacity() * std::mem::size_of::<EagerCullViewport>()
            + self.viewports.iter().map(|v| {
                (v.pinned_children.capacity() + v.revealed_rows.capacity()) * std::mem::size_of::<u32>()
                    + v.cache.estimated_bytes()
            }).sum::<usize>()
    }

    #[inline]
    #[doc(hidden)] pub fn has_incomplete_overscan(&self) -> bool {
        self.viewports.iter().any(|v| v.has_deferred && v.overscan_incomplete)
    }

    /// Whether `vp_id` has deferred offscreen rows that would be uncovered at `scroll_y`.
    #[inline]
    #[doc(hidden)] pub fn needs_materialize_at(&self, vp_id: NodeId, scroll_y: f32) -> bool {
        self.viewports.iter().find(|v| v.vp_id == vp_id)
            .is_some_and(|v| v.needs_materialize(scroll_y, v.viewport_h))
    }

    /// Remaps persisted slot indices after compaction (`remap[old] = new`, `u32::MAX` = removed),
    /// dropping fresh viewports whose viewport/list/parent slot was removed (or all viewports if
    /// the entire store compacted to empty), and clearing `indices_fresh` if any row slot mapped
    /// to `u32::MAX` so surviving deferred rows still materialize via `list_id` on demand.
    #[doc(hidden)] pub fn remap_or_clear(&mut self, remap: &[u32]) {
        if self.viewports.is_empty() || remap.is_empty()
            || remap.iter().enumerate().all(|(i, &r)| u32::try_from(i).is_ok_and(|u| r == u))
        {
            return;
        }
        let new_slot_cap = remap.iter().filter(|&&r| r != u32::MAX).map(|&r| r as usize + 1).max().unwrap_or(0);
        if new_slot_cap == 0 {
            self.viewports.clear();
            self.bump_mutation_gen();
            return;
        }
        let mut changed = false;
        self.viewports.retain_mut(|v| {
            let (keep, dirty) = v.cache.remap_for_compaction(remap, new_slot_cap);
            changed |= dirty;
            keep
        });
        if changed { self.bump_mutation_gen(); }
    }

    /// Drops entries whose viewport or list node is no longer present in `tree`, and invalidates
    /// cached row-slot indices on surviving entries whenever a splice alters live counts, slot
    /// capacity, or `vp_idx`/`list_idx`/`list_parent`.
    #[doc(hidden)] pub fn prune_for_tree(&mut self, tree: &types::TreeState) {
        let (slot_cap, present_count) = (tree.slot_cap(), tree.present_count());
        let mut changed = false;
        self.viewports.retain_mut(|v| {
            let Some(vp_idx) = tree.slot_of_id(v.vp_id).filter(|&i| tree.is_present(i)) else {
                changed = true;
                return false;
            };
            let Some(list_idx) = tree.slot_of_id(v.list_id).filter(|&i| tree.is_present(i)) else {
                changed = true;
                return false;
            };
            if v.cache.present_count != present_count
                || v.cache.slot_cap != slot_cap
                || v.cache.vp_idx != vp_idx
                || v.cache.list_idx != list_idx
                || v.cache.has_nested_virtual
                || tree.node(list_idx).parent() != v.cache.list_parent
            {
                changed |= std::mem::take(&mut v.cache.indices_fresh);
                v.cache.dense_preorder = false;
            }
            true
        });
        if changed { self.bump_mutation_gen(); }
    }
}

struct PlannedList {
    vp_idx: usize,
    list_idx: usize,
    list_parent: Option<usize>,
    list_id: NodeId,
    list_align: AlignItems,
    web_focus: bool,
    has_external_targets: bool,
    has_nested_virtual: bool,
    rows_slot_sorted: bool,
    dense_preorder: bool,
    row_ids_hash: u64,
    #[doc(hidden)] pub scroll_y: f32,
    pinned_bottom: bool,
    rows: Rc<[RowSpan]>,
    static_pinned: Rc<[u32]>,
    pinned_children: Vec<u32>,
    dirty_row_slots: Option<Vec<u32>>,
}

impl PlannedList {
    #[inline(always)]
    fn is_row_dirty(&self, row_slot: usize) -> bool {
        match self.dirty_row_slots.as_deref() {
            None => true,
            Some([]) => false,
            Some(dirty) => dirty.binary_search(&(row_slot as u32)).is_ok(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn to_viewport(
        &self, nodes_gen: u64, slot_cap: usize, present_count: usize,
        vp_id: NodeId, list_id: NodeId, list_top: f32, viewport_h: f32, content_h: f32,
        scroll_y: f32, mat_y0: f32, mat_y1: f32, active_start: u32, active_end: u32,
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
                nodes_gen, slot_cap, present_count, row_count: self.rows.len(),
                vp_idx: self.vp_idx, list_idx: self.list_idx,
                list_parent: self.list_parent, list_align: self.list_align,
                web_focus: self.web_focus, has_external_targets: self.has_external_targets,
                has_nested_virtual: self.has_nested_virtual,
                rows_slot_sorted: self.rows_slot_sorted, dense_preorder: self.dense_preorder,
                indices_fresh: true, row_ids_hash: self.row_ids_hash,
                rows: Rc::clone(&self.rows),
                static_pinned: Rc::clone(&self.static_pinned),
            },
        }
    }
}

/// Pre-solve culling plan prepared from `m.tree` and installed onto `taffy`.
#[derive(Default)]
#[doc(hidden)] pub struct CullPlan {
    lists: Vec<PlannedList>,
}

impl CullPlan {
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool { self.lists.is_empty() }
}

#[inline]
fn taffy_ancestors(nodes: &[Node], parent: Option<usize>) -> impl Iterator<Item = SlotId> + '_ {
    std::iter::successors(parent, |&p| nodes[p].parent()).map(|p| nodes[p].taffy)
}

#[inline]
fn resolve_node_id(n: &Node, path_ids: &HashMap<types::NodePath, NodeId>) -> Option<NodeId> {
    if n.id != NodeId(0) { Some(n.id) } else { path_ids.get(n.path.as_str()).copied() }
}

#[inline]
fn ensure_slot_node_id(
    tree: &mut types::TreeState, undo: &mut types::CommitUndo, record_undo: bool, slot: usize,
) -> NodeId {
    let cur = tree.node(slot).id;
    if cur != NodeId(0) { return cur; }
    let path = tree.node(slot).path.clone();
    let id = if let Some(&existing) = tree.path_ids.get(path.as_str()) {
        existing
    } else {
        let next = NodeId(tree.next_id);
        tree.next_id += 1;
        tree.path_ids.insert(path, next);
        next
    };
    if record_undo && !undo.inserted.contains(&slot) {
        tree.record_node_mutation(slot, undo, None);
    }
    tree.node_mut(slot).id = id;
    tree.record_built_id_change(slot, cur, id, undo.saved_valid.then_some(undo));
    tree.insert_index(id, slot, undo);
    id
}

/// Discovers eligible definite-height vertical scroll lists, repairs Taffy cache coherence for
/// previously-culled lists that changed window or became ineligible, and installs
/// [`ScrollCullTarget`]s onto `taffy` before layout solves.
#[doc(hidden)] pub fn prepare_cull_plan(
    m: &mut Measurement<'_>, taffy: &mut LayoutEngine,
) -> CullPlan {
    let mut plan = CullPlan::default();
    let eligible_globally = taffy.supports_subtree_layout()
        && !m.a11y_active
        && !m.selection_active
        && !m.content_sizing.fits_any()
        && !m.eager_scroll_cull_disabled
        && m.tree.present_count() >= MIN_SCROLL_CULL_ROWS;

    if eligible_globally {
        let tree: &types::TreeState = &m.tree;
        let external_targets = collect_external_targets(tree, m.prev_eager_culls, &m.delta);
        let pin_ctx = PinContext {
            focused: m.focused,
            web_focus: m.defaults.web_focus,
            layout_reads: &m.layout_reads,
            external_targets: &external_targets,
        };
        let mut taffy_targets = Vec::new();
        let mut cursor = tree.walk_present_skip();
        while let Some(i) = cursor.next() {
            let vp = tree.node(i);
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
                continue;
            }
            let vp_path = vp.path.as_str();
            if m.retained.is_active()
                && (m.retained.enclosing_id(vp_path).is_some()
                    || m.retained.has_at(vp_path)
                    || m.retained.has_under(vp_path)
                    || m.retained.has_staged_under(vp_path))
            {
                continue;
            }
            if !list_style_eligible(taffy.style(vp.taffy)) { continue; }
            let mut vp_children = tree.children(i).filter(|&c| tree.is_present(c));
            let Some(first_c) = vp_children.next() else { continue; };
            let list_idx = if vp_children.next().is_none() {
                let cn = tree.node(first_c);
                if !wrapper_style_eligible(cn, taffy.style(cn.taffy)) { continue; }
                first_c
            } else {
                i
            };
            let list_node = tree.node(list_idx);
            let list_align = taffy.style(list_node.taffy).align_items();
            let vp_id = resolve_node_id(vp, &tree.path_ids).unwrap_or(NodeId(0));
            let list_id = resolve_node_id(list_node, &tree.path_ids).unwrap_or(NodeId(0));
            let prev = (vp_id != NodeId(0) && list_id != NodeId(0))
                .then(|| m.prev_eager_culls.iter().find(|p| p.vp_id == vp_id && p.list_id == list_id))
                .flatten();
            let Some(resolved) = resolve_list_rows(
                tree, taffy, list_idx, list_align, &pin_ctx, prev, &m.delta,
            ) else {
                continue;
            };
            let mut pinned_children = resolved.pinned_children;
            if m.scroll_requests.owns(vp_path) {
                merge_scroll_request_pins(
                    tree, list_idx, &resolved.rows, vp_path, m.scroll_requests, &mut pinned_children,
                );
            }
            let vp_spec = vp.scroll.unwrap_or_default();
            let scroll_st = (vp_id != NodeId(0)).then(|| m.scrolls.get(&vp_id)).flatten();
            let pinned_bottom = vp_spec.stick_bottom && scroll_st.is_none_or(|s| s.pinned());
            let scroll_y = scroll_st.map_or(0.0, |s| s.offset.max(0.0) as f32);

            let list_slot = list_node.taffy;
            let needs_dirty = if let Some(p) = prev {
                (scroll_y - p.scroll_y).abs() > 1e-3
                    || p.needs_materialize(scroll_y, p.viewport_h)
                    || p.pinned_bottom != pinned_bottom
                    || p.pinned_children != pinned_children
            } else {
                resolved.rows.iter().any(|r| {
                    let rs = r.row_slot as usize;
                    !taffy.has_cached_layout(tree.node(rs).taffy)
                        || tree.walk_present_from(rs).skip(1).any(|s| tree.node(s).deferred_offscreen())
                })
            };
            if needs_dirty && taffy.has_cached_layout(list_slot) {
                taffy.mark_dirty_and_ancestors(
                    list_slot,
                    taffy_ancestors(tree.slots_slice(), list_node.parent()),
                );
            }
            taffy_targets.push(ScrollCullTarget::new(
                list_slot, vp.taffy, scroll_y, OVERSCAN_VIEWPORTS, pinned_bottom, pinned_children.clone(),
            ));
            plan.lists.push(PlannedList {
                vp_idx: i, list_idx, list_parent: list_node.parent(), list_id, list_align,
                web_focus: m.defaults.web_focus,
                has_external_targets: resolved.has_external_targets,
                has_nested_virtual: resolved.has_nested_virtual,
                rows_slot_sorted: resolved.rows_slot_sorted,
                dense_preorder: resolved.dense_preorder,
                row_ids_hash: resolved.row_ids_hash,
                scroll_y, pinned_bottom,
                rows: resolved.rows, static_pinned: resolved.static_pinned,
                pinned_children, dirty_row_slots: resolved.dirty_row_slots,
            });
            cursor.skip_subtree(i);
        }
        if !taffy_targets.is_empty() { taffy.set_scroll_cull_targets(taffy_targets); }
    }

    if !m.prev_eager_culls.is_empty() {
        let tree: &mut types::TreeState = &mut m.tree;
        let undo = &mut m.undo;
        let record_undo = m.committing && undo.saved_valid && undo.inserted.is_empty();
        let scale = m.env.scale;
        let scale_bits = scale.to_bits();
        let mut changed = false;
        for prev in m.prev_eager_culls {
            if !prev.has_deferred
                || plan.lists.iter().any(|p| p.list_id == prev.list_id && p.list_id != NodeId(0))
            {
                continue;
            }
            let list_idx = tree.slot_of_id(prev.list_id)
                .filter(|&s| tree.is_present(s))
                .or_else(|| {
                    tree.walk_present()
                        .find(|&s| resolve_node_id(tree.node(s), &tree.path_ids) == Some(prev.list_id))
                });
            if let Some(list_idx) = list_idx {
                let lm = tree.split_layout_mut();
                let mut cur = Some(list_idx);
                while let Some(s) = cur {
                    cur = next_present_in_subtree(lm.nodes, lm.topo, list_idx, s);
                    clear_node_deferred(lm.nodes, s, undo, record_undo, &mut changed);
                    taffy.clear_slot_cache(lm.nodes[s].taffy);
                    ensure_node_text_shape(&mut lm.nodes[s], scale_bits, scale);
                }
                taffy.mark_dirty_and_ancestors(
                    lm.nodes[list_idx].taffy,
                    taffy_ancestors(lm.nodes, lm.nodes[list_idx].parent()),
                );
            }
        }
        if !eligible_globally && let Some(root) = tree.root_slot().filter(|&r| tree.is_present(r)) {
            let lm = tree.split_layout_mut();
            let mut cur = Some(root);
            while let Some(s) = cur {
                cur = next_present_in_subtree(lm.nodes, lm.topo, root, s);
                if clear_node_deferred(lm.nodes, s, undo, record_undo, &mut changed) {
                    taffy.clear_slot_cache(lm.nodes[s].taffy);
                }
                ensure_node_text_shape(&mut lm.nodes[s], scale_bits, scale);
            }
        }
        if changed {
            m.memo_reuse.defer_flag_gen = m.memo_reuse.defer_flag_gen.wrapping_add(1);
        }
    }

    plan
}

#[inline(always)]
fn row_already_deferred_fast(
    taffy: &LayoutEngine, nodes: &[Node], topo: &[types::SlotTopo], row_slot: usize,
) -> bool {
    if taffy.has_cached_layout(nodes[row_slot].taffy) { return false; }
    let Some(first_slot) = first_present_child(nodes, topo, row_slot) else { return true; };
    let first = &nodes[first_slot];
    if !first.deferred_offscreen() || taffy.has_cached_layout(first.taffy) { return false; }
    #[cfg(debug_assertions)]
    {
        let mut cur = Some(first_slot);
        while let Some(s) = cur {
            let n = &nodes[s];
            debug_assert!(
                n.deferred_offscreen() && !taffy.has_cached_layout(n.taffy) && n.text_layout().is_none(),
                "unchanged deferred offscreen row invariant broken"
            );
            cur = next_present_in_subtree(nodes, topo, row_slot, s);
        }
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
fn clear_node_deferred(nodes: &mut [Node], s: usize, undo: &mut types::CommitUndo, record_undo: bool, changed: &mut bool) -> bool {
    let n = &mut nodes[s];
    if !n.deferred_offscreen() { return false; }
    if record_undo { undo.record_updated_node(s, n.clone()); }
    n.set_deferred_offscreen(false);
    *changed = true;
    true
}

#[inline]
fn clear_subtree_deferred(
    nodes: &mut [Node], topo: &[types::SlotTopo], undo: &mut types::CommitUndo,
    record_undo: bool, root: usize, include_root: bool, changed: &mut bool,
) {
    let mut cur = if include_root { Some(root) } else { next_present_in_subtree(nodes, topo, root, root) };
    while let Some(s) = cur {
        cur = next_present_in_subtree(nodes, topo, root, s);
        clear_node_deferred(nodes, s, undo, record_undo, changed);
    }
}

#[inline]
fn undefer_all_rows(
    nodes: &mut [Node], topo: &[types::SlotTopo], undo: &mut types::CommitUndo,
    record_undo: bool, rows: &[RowSpan], scale: f32, changed: &mut bool,
) {
    for row in rows {
        let rs = row.row_slot as usize;
        clear_subtree_deferred(nodes, topo, undo, record_undo, rs, true, changed);
        ensure_row_text_shapes(nodes, topo, rs, scale);
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn defer_row_if_needed(
    taffy: &mut LayoutEngine, nodes: &mut [Node], topo: &[types::SlotTopo], text: &mut TextSystem,
    undo: &mut types::CommitUndo, record_undo: bool, row_dirty: bool, row_slot: usize, changed: &mut bool,
) {
    if !row_dirty && row_already_deferred_fast(taffy, nodes, topo, row_slot) { return; }
    if record_undo {
        let mut cur = next_present_in_subtree(nodes, topo, row_slot, row_slot);
        while let Some(s) = cur {
            let n = &nodes[s];
            if !n.deferred_offscreen() || n.text_layout().is_some() { undo.record_updated_node(s, n.clone()); }
            cur = next_present_in_subtree(nodes, topo, row_slot, s);
        }
    }
    *changed |= defer_offscreen_row(taffy, nodes, topo, text, row_slot);
}

#[inline(always)]
#[doc(hidden)] pub fn defer_offscreen_row(
    taffy: &mut LayoutEngine, nodes: &mut [Node], topo: &[types::SlotTopo],
    text: &mut TextSystem, row_slot: usize,
) -> bool {
    if row_slot >= nodes.len() || row_slot >= topo.len() || nodes[row_slot].geom_flags.is_exiting() {
        return false;
    }
    let mut already_deferred = !taffy.has_cached_layout(nodes[row_slot].taffy);
    if already_deferred {
        let mut cur = next_present_in_subtree(nodes, topo, row_slot, row_slot);
        while let Some(s) = cur {
            let n = &nodes[s];
            if !n.deferred_offscreen() || taffy.has_cached_layout(n.taffy) || n.text_layout().is_some() {
                already_deferred = false;
                break;
            }
            cur = next_present_in_subtree(nodes, topo, row_slot, s);
        }
    }
    if already_deferred { return false; }
    let mut cur = Some(row_slot);
    while let Some(s) = cur {
        taffy.clear_slot_cache(nodes[s].taffy);
        cur = next_present_in_subtree(nodes, topo, row_slot, s);
    }
    let text_epoch = text.text_epoch();
    let mut changed = false;
    let mut cur = next_present_in_subtree(nodes, topo, row_slot, row_slot);
    while let Some(s) = cur {
        cur = next_present_in_subtree(nodes, topo, row_slot, s);
        let n = &mut nodes[s];
        set_deferred_tracked(n, true, &mut changed);
        if n.text_layout().is_some() {
            let fresh_epoch = n.text_epoch() == text_epoch;
            if let Some(laid) = n.take_text_layout() && fresh_epoch {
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
    m: &mut Measurement<'_>, taffy: &mut LayoutEngine, text: &mut TextSystem,
    scale: f32, plan: &CullPlan,
) -> Vec<EagerCullViewport> {
    if plan.is_empty() { return Vec::new(); }
    let results = {
        let mut r = cache::take_cull_results();
        r.extend(taffy.scroll_cull_targets().iter().map(|t| t.result));
        r
    };
    let tree: &mut types::TreeState = &mut m.tree;
    let undo = &mut m.undo;
    let record_undo = m.committing && undo.saved_valid;
    let record_defer_undo = record_undo && undo.inserted.is_empty();
    let (nodes_gen, slot_cap, present_count) = (tree.nodes_gen(), tree.slot_cap(), tree.present_count());
    let mut out = Vec::new();
    let mut changed = false;

    for (pl, &target_result) in plan.lists.iter().zip(results.iter()) {
        let vp_id = ensure_slot_node_id(tree, undo, record_undo, pl.vp_idx);
        let list_id = ensure_slot_node_id(tree, undo, record_undo, pl.list_idx);
        let lm = tree.split_layout_mut();

        if let Some(res) = target_result {
            if res.culled_count == 0 {
                undefer_all_rows(lm.nodes, lm.topo, undo, record_defer_undo, &pl.rows, scale, &mut changed);
                continue;
            }
            for (k, row) in pl.rows.iter().enumerate() {
                let active = (k >= res.active_start as usize && k < res.active_end as usize)
                    || k == 0
                    || pl.pinned_children.binary_search(&(k as u32)).is_ok();
                let rs = row.row_slot as usize;
                clear_node_deferred(lm.nodes, rs, undo, record_defer_undo, &mut changed);
                if active {
                    clear_subtree_deferred(lm.nodes, lm.topo, undo, record_defer_undo, rs, false, &mut changed);
                    ensure_row_text_shapes(lm.nodes, lm.topo, rs, scale);
                } else {
                    defer_row_if_needed(taffy, lm.nodes, lm.topo, text, undo, record_defer_undo, pl.is_row_dirty(rs), rs, &mut changed);
                }
            }
            out.push(pl.to_viewport(
                nodes_gen, slot_cap, present_count, vp_id, list_id, res.list_top, res.viewport_h,
                res.content_h, res.scroll_y, res.mat_y0, res.mat_y1, res.active_start, res.active_end,
            ));
            continue;
        }

        // Taffy cache hit on `list_slot`: verify every active row actually has solved layout
        // caches and defer offscreen rows.
        let vp_bl = taffy.box_layout(lm.nodes[pl.vp_idx].taffy);
        let list_bl = taffy.box_layout(lm.nodes[pl.list_idx].taffy);
        let vp_h = vp_bl.h;
        if !vp_h.is_finite() || vp_h <= 0.0 {
            undefer_all_rows(lm.nodes, lm.topo, undo, record_defer_undo, &pl.rows, scale, &mut changed);
            continue;
        }
        let same_node = pl.list_idx == pl.vp_idx;
        let list_top = if same_node { 0.0 } else { list_bl.y };
        let bottom_inset = if same_node { vp_bl.inset[3] } else { list_bl.inset[3] };
        let last_row_end = pl.rows.last().map_or(0.0, |r| {
            let b = taffy.box_layout(lm.nodes[r.row_slot as usize].taffy);
            b.y + b.h + bottom_inset
        });
        let content_h = if same_node { last_row_end } else { list_bl.h.max(last_row_end) };
        let eff_scroll_y = if pl.pinned_bottom { (list_top + content_h - vp_h).max(0.0) } else { pl.scroll_y.max(0.0) };
        let overscan = vp_h * OVERSCAN_VIEWPORTS;
        let mat_y0 = (eff_scroll_y - overscan - list_top).max(0.0);
        let mat_y1 = (eff_scroll_y + vp_h + overscan - list_top).max(0.0);
        let mut any_deferred = false;
        let mut active_start = pl.rows.len() as u32;
        let mut active_end = 0u32;

        for (k, row) in pl.rows.iter().enumerate() {
            let rs = row.row_slot as usize;
            let rbl = taffy.box_layout(lm.nodes[rs].taffy);
            let in_window = (rbl.y + rbl.h) >= mat_y0 && rbl.y <= mat_y1;
            if in_window {
                active_start = active_start.min(k as u32);
                active_end = active_end.max((k + 1) as u32);
            }
            let active = in_window || k == 0 || pl.pinned_children.binary_search(&(k as u32)).is_ok();
            clear_node_deferred(lm.nodes, rs, undo, record_defer_undo, &mut changed);
            if active {
                ensure_row_text_shapes(lm.nodes, lm.topo, rs, scale);
                let mut needs_solve = !taffy.has_cached_layout(lm.nodes[rs].taffy);
                if !needs_solve {
                    let mut cur = next_present_in_subtree(lm.nodes, lm.topo, rs, rs);
                    while let Some(s) = cur {
                        let n = &lm.nodes[s];
                        if n.deferred_offscreen() || !taffy.has_cached_layout(n.taffy) {
                            needs_solve = true;
                            break;
                        }
                        cur = next_present_in_subtree(lm.nodes, lm.topo, rs, s);
                    }
                }
                if needs_solve {
                    solve_single_row_subtree(taffy, lm.nodes, lm.topo, lm.tables, text, scale, rs);
                }
                clear_subtree_deferred(lm.nodes, lm.topo, undo, record_defer_undo, rs, false, &mut changed);
            } else {
                any_deferred = true;
                defer_row_if_needed(taffy, lm.nodes, lm.topo, text, undo, record_defer_undo, pl.is_row_dirty(rs), rs, &mut changed);
            }
        }
        if any_deferred {
            out.push(pl.to_viewport(
                nodes_gen, slot_cap, present_count, vp_id, list_id, list_top, vp_h, content_h,
                eff_scroll_y, mat_y0, mat_y1, active_start, active_end,
            ));
        }
    }

    if changed {
        m.memo_reuse.defer_flag_gen = m.memo_reuse.defer_flag_gen.wrapping_add(1);
    }
    out
}
