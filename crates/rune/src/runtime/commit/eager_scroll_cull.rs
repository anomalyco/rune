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

mod materialize;

use rune_taffy::{MIN_SCROLL_CULL_ROWS, ScrollCullTarget};
use taffy::style::{CoreStyle, Direction, ExpandedDimension, FlexboxContainerStyle};

use super::*;
use crate::el::{Flow, Pin};
use materialize::solve_single_row_subtree;

/// Generous overscan in viewport heights above and below the visible scrollport.
const OVERSCAN_VIEWPORTS: f32 = 1.0;
/// Proactive trigger margin (fraction of viewport height) before reaching the materialized edge.
const TRIGGER_MARGIN_VIEWPORTS: f32 = 0.25;

/// Committed offscreen-cull metadata for one active vertical scroll list.
#[derive(Clone, Debug)]
pub(in crate::runtime) struct EagerCullViewport {
    pub(in crate::runtime) vp_id: NodeId,
    pub(in crate::runtime) list_id: NodeId,
    pub(in crate::runtime) list_top: f32,
    pub(in crate::runtime) viewport_h: f32,
    pub(in crate::runtime) content_h: f32,
    pub(in crate::runtime) scroll_y: f32,
    pub(in crate::runtime) mat_y0: f32,
    pub(in crate::runtime) mat_y1: f32,
    pub(in crate::runtime) pinned_bottom: bool,
    pub(in crate::runtime) has_deferred: bool,
    pub(in crate::runtime) pinned_children: Vec<u32>,
}

impl EagerCullViewport {
    #[inline]
    pub(in crate::runtime) fn is_pinned(&self, row_ordinal: u32) -> bool {
        row_ordinal == 0 || self.pinned_children.binary_search(&row_ordinal).is_ok()
    }

    /// Whether scrolling to `cur_scroll_y` at viewport height `cur_vp_h` approaches or crosses
    /// an unmaterialized edge of `[mat_y0, mat_y1]`.
    #[inline]
    pub(in crate::runtime) fn needs_materialize(&self, cur_scroll_y: f32, cur_vp_h: f32) -> bool {
        if !self.has_deferred
            || !cur_scroll_y.is_finite()
            || !cur_vp_h.is_finite()
            || cur_vp_h <= 0.0
        {
            return false;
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
pub(in crate::runtime) struct EagerScrollCullState {
    pub(super) viewports: Vec<EagerCullViewport>,
    #[cfg(test)]
    pub(in crate::runtime) disable_for_test: bool,
}

impl EagerScrollCullState {
    #[inline]
    pub(in crate::runtime) fn is_empty(&self) -> bool {
        self.viewports.is_empty()
    }

    #[inline]
    pub(in crate::runtime) fn viewports(&self) -> &[EagerCullViewport] {
        &self.viewports
    }

    #[inline]
    pub(in crate::runtime) fn set(&mut self, viewports: Vec<EagerCullViewport>) {
        self.viewports = viewports;
    }

    #[inline]
    pub(in crate::runtime) fn shrink(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.viewports, 4);
    }

    #[inline]
    pub(in crate::runtime) fn estimated_bytes(&self) -> usize {
        self.viewports.capacity() * std::mem::size_of::<EagerCullViewport>()
            + self
                .viewports
                .iter()
                .map(|v| v.pinned_children.capacity() * std::mem::size_of::<u32>())
                .sum::<usize>()
    }

    /// Whether `vp_id` has deferred offscreen rows that would be uncovered at `scroll_y`.
    #[inline]
    pub(in crate::runtime) fn needs_materialize_at(&self, vp_id: NodeId, scroll_y: f32) -> bool {
        self.viewports
            .iter()
            .find(|v| v.vp_id == vp_id)
            .is_some_and(|v| v.needs_materialize(scroll_y, v.viewport_h))
    }

    /// Drops entries whose viewport or list node left `node_index` after a remount or splice.
    pub(in crate::runtime) fn prune_for_nodes(&mut self, node_index: &NodeIndex, present_len: usize) {
        self.viewports.retain(|v| {
            node_index.get(&v.vp_id).is_some_and(|&i| i < present_len)
                && node_index.get(&v.list_id).is_some_and(|&i| i < present_len)
        });
    }
}

#[derive(Clone, Copy)]
struct RowSpan {
    start: u32,
    end: u32,
}

struct PlannedList {
    vp_idx: usize,
    list_idx: usize,
    list_id: NodeId,
    scroll_y: f32,
    pinned_bottom: bool,
    rows: Vec<RowSpan>,
    pinned_children: Vec<u32>,
}

/// Pre-solve culling plan prepared from `nodes` and installed onto `taffy`.
#[derive(Default)]
pub(super) struct CullPlan {
    lists: Vec<PlannedList>,
}

impl CullPlan {
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.lists.is_empty()
    }
}

#[inline(always)]
fn fixed_lp(d: LengthPercentage) -> Option<f32> {
    let raw = d.into_raw();
    (raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()).then(|| raw.value())
}

#[inline(always)]
fn fixed_or_auto_lpa(v: LengthPercentageAuto) -> Option<Option<f32>> {
    let raw = v.into_raw();
    match raw.tag() {
        CompactLength::AUTO_TAG => Some(None),
        CompactLength::LENGTH_TAG if raw.value().is_finite() => Some(Some(raw.value())),
        _ => None,
    }
}

#[inline(always)]
fn rect_lp_all_fixed(r: Rect<LengthPercentage>) -> bool {
    fixed_lp(r.left).is_some()
        && fixed_lp(r.right).is_some()
        && fixed_lp(r.top).is_some()
        && fixed_lp(r.bottom).is_some()
}

#[inline(always)]
fn margin_no_auto(r: Rect<LengthPercentageAuto>) -> bool {
    !r.left.is_auto() && !r.right.is_auto() && !r.top.is_auto() && !r.bottom.is_auto()
}

#[inline(always)]
fn inset_all_auto(r: Rect<LengthPercentageAuto>) -> bool {
    r.left.is_auto() && r.right.is_auto() && r.top.is_auto() && r.bottom.is_auto()
}

/// Fast fail-closed style check matching `rune_taffy::flex::cull::try_compute_culled_column_layout`.
#[inline]
fn list_style_eligible(st: &CompactStyle) -> bool {
    st.display() == Display::Flex
        && st.flex_direction() == FlexDirection::Column
        && st.flex_wrap() == FlexWrap::NoWrap
        && st.direction() == Direction::Ltr
        && st.box_sizing() == BoxSizing::BorderBox
        && st.aspect_ratio().is_none()
        && !st.whole_rows_column()
        && st.scrollbar_width() == 0.0
        && matches!(
            st.justify_content().keyword,
            AlignContentKeyword::Normal
                | AlignContentKeyword::Stretch
                | AlignContentKeyword::Start
                | AlignContentKeyword::FlexStart
        )
        && matches!(
            st.align_content().keyword,
            AlignContentKeyword::Normal
                | AlignContentKeyword::Stretch
                | AlignContentKeyword::Start
                | AlignContentKeyword::FlexStart
        )
        && fixed_lp(st.gap().height).is_some_and(|g| g >= 0.0)
}

#[inline]
fn child_row_style_eligible(cs: &CompactStyle, list_align: AlignItems) -> bool {
    if cs.display() == Display::None
        || !matches!(cs.position(), Position::Static | Position::Relative)
        || (cs.position() == Position::Relative && !inset_all_auto(cs.inset()))
        || cs.box_sizing() != BoxSizing::BorderBox
        || cs.direction() != Direction::Ltr
        || cs.aspect_ratio().is_some()
        || cs.flex_grow() != 0.0
        || cs.flex_shrink() != 0.0
        || cs.scrollbar_width() != 0.0
        || !margin_no_auto(cs.margin())
        || !rect_lp_all_fixed(cs.padding())
        || !rect_lp_all_fixed(cs.border())
    {
        return false;
    }
    let h = match cs.size().height.expand() {
        ExpandedDimension::Length(v) if v.is_finite() && v >= 0.0 => v,
        _ => return false,
    };
    match cs.flex_basis().expand() {
        ExpandedDimension::Auto => {}
        ExpandedDimension::Length(fb) if fb == h => {}
        _ => return false,
    }
    if fixed_or_auto_lpa(cs.min_size().height).is_none_or(|mn| mn.is_some_and(|v| v > h)) {
        return false;
    }
    if fixed_or_auto_lpa(cs.max_size().height).is_none_or(|mx| mx.is_some_and(|v| v < h)) {
        return false;
    }
    let eff_align = match cs.align_self().unwrap_or(list_align).keyword {
        AlignItemsKeyword::Normal => AlignItemsKeyword::Stretch,
        kw => kw,
    };
    match cs.size().width.expand() {
        ExpandedDimension::Length(v) => v.is_finite(),
        ExpandedDimension::Percent(p) => p.is_finite(),
        ExpandedDimension::Auto => eff_align == AlignItemsKeyword::Stretch,
        ExpandedDimension::Stretch => true,
        _ => false,
    }
}

/// Whether `node` carries any feature that requires eager layout/shaping even while offscreen
/// (out-of-flow positioning, overlays, sticky, nested scroll/growth/virtual, text input, live or
/// animated bindings, layout/visibility observers, secure/redacted/inline/reveal text, focus, or
/// an active `Cx::layout` read).
#[inline]
fn node_pins_row(
    n: &Node,
    is_row_root: bool,
    focused: Option<&str>,
    layout_reads: &layout_read::LayoutReads,
) -> bool {
    if !n.in_flow()
        || n.vis_flags.raise()
        || n.virtual_list()
        || n.virtual_items()
        || n.is_secure()
        || n.in_secure()
        || n.flow() != Flow::Ltr
        || n.pin() != Pin::Flowing
    {
        return true;
    }
    if let Some(fp) = focused
        && (n.path.as_str() == fp
            || (is_row_root
                && fp.len() > n.path.len()
                && fp.starts_with(n.path.as_str())
                && fp.as_bytes()[n.path.len()] == b'/'))
    {
        return true;
    }
    if !is_row_root && !layout_reads.is_empty() {
        let key = n.key.as_deref();
        let path = n.path.as_str();
        if layout_reads
            .iter()
            .any(|r| r.key == path || key.is_some_and(|k| r.key == k))
        {
            return true;
        }
    }
    if let Some(c) = n.cold.get() {
        if c.scroll.is_some() || c.transition.is_some() {
            return true;
        }
        if let Some(r) = c.rare.get()
            && (r.input.is_some()
                || !r.live.is_empty()
                || r.looping.is_some()
                || r.matched.is_some()
                || r.above.is_some()
                || r.portal.is_some()
                || r.span_y_of.is_some()
                || r.sticky.is_some()
                || r.growth.is_some()
                || r.aspect_fit.is_some()
                || r.pixel_aspect.is_some()
                || r.retained_layer.is_some()
                || r.native_view.is_some())
        {
            return true;
        }
    }
    if !is_row_root
        && let Some(h) = n.handlers.get()
        && let Some(r) = h.rare.get()
        && (r.on_layout.is_some()
            || r.on_screen_layout.is_some()
            || r.on_drawn_layout.is_some()
            || r.on_visible.is_some()
            || r.on_intersection.is_some()
            || r.drawn_rect.is_some()
            || r.reveal_caret.is_some())
    {
        return true;
    }
    if let Some(spec) = n.text_spec()
        && (spec.reveal >= 0.0
            || spec.redacted
            || spec.by_paragraph(false)
            || spec.cold.live.is_some()
            || spec.cold.advance_in.is_some()
            || text_layout::needs_inline_placement(spec))
    {
        return true;
    }
    false
}

#[inline]
pub(super) fn subtree_end(nodes: &[Node], root: usize) -> usize {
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
pub(super) fn prepare_cull_plan(
    m: &Measurement<'_>,
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
) -> CullPlan {
    let mut plan = CullPlan::default();
    let eligible_globally = taffy.supports_subtree_layout()
        && !m.a11y_active
        && !m.selection_active
        && !m.content_sizing.fits_any()
        && !m.eager_scroll_cull_disabled
        && nodes.len() >= MIN_SCROLL_CULL_ROWS;

    if eligible_globally {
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
                || vp.retained_layer.is_some()
                || vp.scroll_snap.is_some()
                || vp.stick_bottom_stop.is_some()
                || m.scroll_requests.owns(vp.path.as_str())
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
            let vp_end = subtree_end(nodes, i);
            if vp_end - i < MIN_SCROLL_CULL_ROWS || !list_style_eligible(taffy.style(vp.taffy)) {
                i += 1;
                continue;
            }

            let mut vp_direct_count = 0usize;
            let mut first_child = None;
            for (j, child) in nodes.iter().enumerate().take(vp_end).skip(i + 1) {
                if child.parent() == Some(i) {
                    vp_direct_count += 1;
                    if first_child.is_none() {
                        first_child = Some(j);
                    }
                    if vp_direct_count > 1 {
                        break;
                    }
                }
            }

            let list_idx = if vp_direct_count == 1 {
                let Some(c) = first_child else {
                    i += 1;
                    continue;
                };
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
                    && list_style_eligible(cst)
                    && matches!(cst.position(), Position::Static | Position::Relative)
                    && (cst.position() != Position::Relative || inset_all_auto(cst.inset()))
                    && margin_no_auto(cst.margin());
                if !wrapper_ok {
                    i += 1;
                    continue;
                }
                c
            } else if vp_direct_count >= 2 {
                i
            } else {
                i += 1;
                continue;
            };

            let list_end = if list_idx == i { vp_end } else { subtree_end(nodes, list_idx) };
            let list_align = taffy.style(nodes[list_idx].taffy).align_items();
            let mut rows = Vec::new();
            let mut pinned_children = Vec::new();
            let mut all_valid = true;
            let mut cur = list_idx + 1;
            while cur < list_end {
                if nodes[cur].parent() != Some(list_idx) {
                    all_valid = false;
                    break;
                }
                let row_end = subtree_end(nodes, cur);
                if !child_row_style_eligible(taffy.style(nodes[cur].taffy), list_align) {
                    all_valid = false;
                    break;
                }
                let row_ord = rows.len() as u32;
                let pin = node_pins_row(&nodes[cur], true, m.focused, &m.layout_reads)
                    || nodes[(cur + 1)..row_end]
                        .iter()
                        .any(|d| node_pins_row(d, false, m.focused, &m.layout_reads));
                if pin && row_ord != 0 {
                    pinned_children.push(row_ord);
                }
                rows.push(RowSpan {
                    start: cur as u32,
                    end: row_end as u32,
                });
                cur = row_end;
            }
            if !all_valid || rows.len() < MIN_SCROLL_CULL_ROWS {
                i += 1;
                continue;
            }

            let vp_id = resolve_node_id(&nodes[i], m.path_ids).unwrap_or(NodeId(0));
            let list_id = resolve_node_id(&nodes[list_idx], m.path_ids).unwrap_or(NodeId(0));
            let vp_spec = nodes[i].scroll.unwrap_or_default();
            let scroll_st = (vp_id != NodeId(0)).then(|| m.scrolls.get(&vp_id)).flatten();
            let pinned_bottom = vp_spec.stick_bottom && scroll_st.is_none_or(|s| s.pinned());
            let scroll_y = scroll_st.map_or(0.0, |s| s.offset.max(0.0) as f32);

            let list_slot = nodes[list_idx].taffy;
            let prev = (vp_id != NodeId(0) && list_id != NodeId(0))
                .then(|| {
                    m.prev_eager_culls
                        .iter()
                        .find(|p| p.vp_id == vp_id && p.list_id == list_id)
                })
                .flatten();
            let needs_dirty = if let Some(p) = prev {
                p.needs_materialize(scroll_y, p.viewport_h)
                    || p.pinned_bottom != pinned_bottom
                    || p.pinned_children != pinned_children
            } else {
                rows.iter().any(|r| {
                    nodes[(r.start as usize + 1)..(r.end as usize)]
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
                list_id,
                scroll_y,
                pinned_bottom,
                rows,
                pinned_children,
            });
            i = vp_end;
        }
        if !taffy_targets.is_empty() {
            taffy.set_scroll_cull_targets(taffy_targets);
        }
    }

    if !m.prev_eager_culls.is_empty() {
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
                    n.set_deferred_offscreen(false);
                }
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
                }
            }
        }
    }

    plan
}

/// Applies `DEFERRED_OFFSCREEN` flags and releases offscreen `NodeText::layout`s after Taffy
/// layout finishes, returning the committed [`EagerCullViewport`] descriptors.
pub(super) fn mark_deferred_rows(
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
    let results: Vec<Option<rune_taffy::ScrollCullResult>> = taffy
        .scroll_cull_targets()
        .iter()
        .map(|t| t.result)
        .collect();
    let mut out = Vec::new();

    for (pl, target_result) in plan.lists.iter().zip(results) {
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
                for row in &pl.rows {
                    for n in &mut nodes[(row.start as usize)..(row.end as usize)] {
                        n.set_deferred_offscreen(false);
                    }
                }
                continue;
            }
            for (k, row) in pl.rows.iter().enumerate() {
                let active = (k >= res.active_start as usize && k < res.active_end as usize)
                    || k == 0
                    || pl.pinned_children.binary_search(&(k as u32)).is_ok();
                let start = row.start as usize;
                let end = row.end as usize;
                nodes[start].set_deferred_offscreen(false);
                if active {
                    for n in &mut nodes[(start + 1)..end] {
                        n.set_deferred_offscreen(false);
                    }
                } else {
                    for n in &mut nodes[(start + 1)..end] {
                        n.set_deferred_offscreen(true);
                        if n.text_layout().is_some() {
                            n.set_text_layout(None);
                            n.set_elided(None);
                        }
                    }
                }
            }
            out.push(EagerCullViewport {
                vp_id,
                list_id,
                list_top: res.list_top,
                viewport_h: res.viewport_h,
                content_h: res.content_h,
                scroll_y: res.scroll_y,
                mat_y0: res.mat_y0,
                mat_y1: res.mat_y1,
                pinned_bottom: pl.pinned_bottom,
                has_deferred: true,
                pinned_children: pl.pinned_children.clone(),
            });
            continue;
        }

        // Taffy cache hit on `list_slot`: enforce deferral/materialization directly against
        // cached box layouts so rebuilt nodes never shape 50k offscreen Parley layouts.
        let vp_bl = taffy.box_layout(nodes[pl.vp_idx].taffy);
        let list_bl = taffy.box_layout(nodes[pl.list_idx].taffy);
        let vp_h = vp_bl.h;
        if !vp_h.is_finite() || vp_h <= 0.0 {
            for row in &pl.rows {
                for n in &mut nodes[(row.start as usize)..(row.end as usize)] {
                    n.set_deferred_offscreen(false);
                }
            }
            continue;
        }
        let list_top = if pl.list_idx == pl.vp_idx {
            0.0
        } else {
            list_bl.y
        };
        let content_h = if pl.list_idx == pl.vp_idx {
            pl.rows.last().map_or(0.0, |r| {
                let b = taffy.box_layout(nodes[r.start as usize].taffy);
                b.y + b.h + vp_bl.inset[3]
            })
        } else {
            list_bl.h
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

        for (k, row) in pl.rows.iter().enumerate() {
            let start = row.start as usize;
            let end = row.end as usize;
            let rbl = taffy.box_layout(nodes[start].taffy);
            let in_window = (rbl.y + rbl.h) >= mat_y0 && rbl.y <= mat_y1;
            let active =
                in_window || k == 0 || pl.pinned_children.binary_search(&(k as u32)).is_ok();
            nodes[start].set_deferred_offscreen(false);
            if active {
                if nodes[(start + 1)..end].iter().any(Node::deferred_offscreen) {
                    solve_single_row_subtree(taffy, nodes, m.tables, text, scale, start);
                }
                for n in &mut nodes[(start + 1)..end] {
                    n.set_deferred_offscreen(false);
                }
            } else {
                any_deferred = true;
                taffy.clear_slot_cache(nodes[start].taffy);
                for n in &mut nodes[(start + 1)..end] {
                    n.set_deferred_offscreen(true);
                    if n.text_layout().is_some() {
                        n.set_text_layout(None);
                        n.set_elided(None);
                    }
                }
            }
        }
        if any_deferred {
            out.push(EagerCullViewport {
                vp_id,
                list_id,
                list_top,
                viewport_h: vp_h,
                content_h,
                scroll_y: eff_scroll_y,
                mat_y0,
                mat_y1,
                pinned_bottom: pl.pinned_bottom,
                has_deferred: true,
                pinned_children: pl.pinned_children.clone(),
            });
        }
    }

    out
}