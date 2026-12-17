//! Helpers for incremental in-place [`El::live_text_reflow`](crate::El::live_text_reflow) layout,
//! definite-ancestor subtree scoping, layout-spring selection, and `LiveText::set_instant` snaps.

#[doc(hidden)] pub mod pass;
#[doc(hidden)] pub use pass::relayout_text_node;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use pass::{
    SUBTREE_BUMP_AFTER_COMPUTE, SUBTREE_BUMP_BEFORE_RELAYOUT, arm_subtree_epoch_bump,
};

use super::super::*;
use crate::el::{Anchor, Flow, Pin};
use crate::runtime::anchor::{anchor_index_in, boundary_index_live};
use crate::runtime::key_index::KeyIndex;
use crate::runtime::types::InputIndices;

/// One pending in-place text reflow queued by `latch_live` when an
/// [`El::live_text_reflow`](crate::El::live_text_reflow) node's string changes dimensions (or
/// requests an instant snap of an in-flight layout spring via `LiveText::set_instant`).
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct LiveTextReflow {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub instant: bool,
    #[doc(hidden)] pub snap_only: bool,
}

#[inline]
#[doc(hidden)] pub fn is_fixed_length(d: Dimension) -> bool {
    d.into_raw().tag() == CompactLength::LENGTH_TAG
}

#[inline]
fn matches_definite_length(d: Dimension, actual: f32) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG
        && raw.value().is_finite()
        && actual.is_finite()
        && (raw.value() - actual).abs() < 1e-3
}

#[inline]
fn is_fixed_lp(d: LengthPercentage) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()
}

#[inline]
fn is_auto_or_fixed_lpa(d: LengthPercentageAuto) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || (raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite())
}

#[inline]
fn is_auto_fixed_or_percent_lpa(d: LengthPercentageAuto) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || (matches!(raw.tag(), CompactLength::LENGTH_TAG | CompactLength::PERCENT_TAG)
            && raw.value().is_finite())
}

#[inline]
fn rect_is_fixed_lp(r: Rect<LengthPercentage>) -> bool {
    is_fixed_lp(r.left) && is_fixed_lp(r.right) && is_fixed_lp(r.top) && is_fixed_lp(r.bottom)
}

#[inline]
fn rect_is_auto_or_fixed_lpa(r: Rect<LengthPercentageAuto>) -> bool {
    is_auto_or_fixed_lpa(r.left)
        && is_auto_or_fixed_lpa(r.right)
        && is_auto_or_fixed_lpa(r.top)
        && is_auto_or_fixed_lpa(r.bottom)
}

#[inline]
const fn is_baseline(a: AlignItems) -> bool {
    matches!(a.keyword, AlignItemsKeyword::Baseline)
}

/// Exclusive DFS pre-order end index of the subtree rooted at `root`.
#[inline]
#[doc(hidden)] pub fn subtree_end(nodes: &[Node], root: usize) -> usize {
    let mut end = root + 1;
    while end < nodes.len() && nodes[end].parent().is_some_and(|p| p >= root) {
        end += 1;
    }
    end
}

#[inline]
fn is_ancestor_or_eq(nodes: &[Node], anc: usize, mut node: usize) -> bool {
    while node > anc {
        let Some(p) = nodes[node].parent() else { return false };
        node = p;
    }
    node == anc
}

/// Returns `true` when `idx` (with mounted style `st`) sits outside Flex/Grid baseline alignment
/// (`AlignItemsKeyword::Baseline` across `align_self`, `justify_self`, `align_items`, and
/// `justify_items`, including `safe`/`unsafe` modifiers) along its ancestor chain up to root `0`,
/// stopping baseline propagation at `Contain::LAYOUT` or out-of-flow ancestors. When
/// `reject_hidden` is `true`, also returns `false` if any ancestor has `Display::None`. Returns
/// `false` if `idx` or any visited ancestor link is missing or unmounted.
#[doc(hidden)] pub fn outside_baseline_alignment(
    taffy: &LayoutEngine,
    nodes: &[Node],
    idx: usize,
    st: &CompactStyle,
    reject_hidden: bool,
) -> bool {
    let Some(n) = nodes.get(idx) else {
        return false;
    };
    let mut baseline_live = !st.contain().suppresses_baseline() && !st.position().is_out_of_flow();
    if baseline_live
        && (st.align_self().is_some_and(is_baseline) || st.justify_self().is_some_and(is_baseline))
    {
        return false;
    }
    let mut prev = idx;
    let mut cur = n.parent();
    while let Some(p) = cur {
        if !baseline_live && !reject_hidden {
            break;
        }
        if p >= prev {
            return false;
        }
        let Some(pn) = nodes.get(p) else {
            return false;
        };
        let Some(pst) = taffy.mounted_style(pn.id.0, pn.taffy) else {
            return false;
        };
        if reject_hidden && pst.display() == Display::None {
            return false;
        }
        if baseline_live {
            if is_baseline(pst.align_items()) || is_baseline(pst.justify_items()) {
                return false;
            }
            if pst.contain().suppresses_baseline() || pst.position().is_out_of_flow() {
                baseline_live = false;
            } else if pst.align_self().is_some_and(is_baseline)
                || pst.justify_self().is_some_and(is_baseline)
            {
                return false;
            }
        }
        prev = p;
        cur = pn.parent();
    }
    true
}

/// Returns `true` when `idx`'s outer border-box size cannot change from descendant updates and its
/// position and baseline cannot shift enclosing ancestors or siblings. Percentage box-model fields
/// (`padding`, `border`, `margin`, `inset`, `gap`, `min_size`, `max_size`) are permitted here
/// because they resolve against the real parent during full-tree layout while leaving a definite
/// `BorderBox` outer size invariant.
fn has_invariant_outer_box(
    taffy: &LayoutEngine,
    nodes: &[Node],
    idx: usize,
    n: &Node,
    st: &CompactStyle,
) -> bool {
    if n.virtual_list() || n.virtual_items() || n.deferred_offscreen() {
        return false;
    }
    if n.cold.get().is_some_and(|c| c.aspect_fit.is_some() || c.growth.is_some() || c.sticky.is_some()) {
        return false;
    }
    // Require `Position::Relative` or `Position::Absolute` so `idx` forms a positioned containing
    // block for `Absolute` descendants (`Static` does not, while `Fixed` and `Sticky` anchor to
    // the viewport or scroll ancestor).
    if st.display() == Display::None
        || !matches!(st.position(), Position::Relative | Position::Absolute)
        || st.box_sizing() != BoxSizing::BorderBox
        || st.aspect_ratio().is_some()
        || st.is_replaced()
        || st.is_compressible_replaced()
        || st.is_table()
        || !st.scrollbar_width().is_finite()
        || !st.flex_grow().is_finite()
        || !st.flex_shrink().is_finite()
    {
        return false;
    }
    let min_sz = st.min_size();
    let max_sz = st.max_size();
    if !is_auto_fixed_or_percent_lpa(min_sz.width)
        || !is_auto_fixed_or_percent_lpa(min_sz.height)
        || !is_auto_fixed_or_percent_lpa(max_sz.width)
        || !is_auto_fixed_or_percent_lpa(max_sz.height)
    {
        return false;
    }
    let bl = taffy.box_layout(n.taffy);
    if !matches_definite_length(st.size().width, bl.w)
        || !matches_definite_length(st.size().height, bl.h)
    {
        return false;
    }
    let parent_st = match n.parent() {
        Some(p) => {
            if p >= idx {
                return false;
            }
            let Some(pst) = nodes.get(p).and_then(|pn| taffy.mounted_style(pn.id.0, pn.taffy)) else {
                return false;
            };
            Some(pst)
        }
        None => None,
    };
    let basis = st.flex_basis().into_raw();
    if basis.tag() != CompactLength::AUTO_TAG {
        if basis.tag() != CompactLength::LENGTH_TAG || !basis.value().is_finite() {
            return false;
        }
        if let Some(pst) = parent_st
            && pst.display() == Display::Flex
        {
            let is_row = matches!(pst.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);
            let main_actual = if is_row { bl.w } else { bl.h };
            if (basis.value() - main_actual).abs() >= 1e-3 {
                return false;
            }
        }
    }
    // Under a flex parent, shrinking with an automatic (or cyclic percentage) minimum size on a
    // non-scroll axis queries `min-content`, so shrinking interior text can allow `idx` to shrink.
    if st.flex_shrink() != 0.0
        && let Some(pst) = parent_st
        && pst.display() == Display::Flex
    {
        let is_row = matches!(pst.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);
        let main_min = if is_row { min_sz.width } else { min_sz.height };
        let main_ov = if is_row { st.overflow().x } else { st.overflow().y };
        if main_min.into_raw().tag() != CompactLength::LENGTH_TAG && !main_ov.is_scroll_container() {
            return false;
        }
    }
    outside_baseline_alignment(taffy, nodes, idx, st, true)
}

#[inline]
fn is_snap_boundary(taffy: &LayoutEngine, nodes: &[Node], idx: usize) -> bool {
    let Some(n) = nodes.get(idx) else {
        return false;
    };
    let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else {
        return false;
    };
    has_invariant_outer_box(taffy, nodes, idx, n, st)
}

fn is_independent_ancestor(taffy: &LayoutEngine, nodes: &[Node], idx: usize) -> bool {
    let Some(n) = nodes.get(idx) else {
        return false;
    };
    let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else {
        return false;
    };
    // `compute_subtree_layout` solves the subroot as a synthetic root whose `parent_size` equals
    // its own border box rather than its real parent's inner box (and disables vertical margin
    // collapsing), so reject `Display::Block` and any percentage or intrinsic box-model lengths.
    let min_sz = st.min_size();
    let max_sz = st.max_size();
    let gap = st.gap();
    if st.display() == Display::Block
        || !rect_is_fixed_lp(st.padding())
        || !rect_is_fixed_lp(st.border())
        || !rect_is_auto_or_fixed_lpa(st.margin())
        || !rect_is_auto_or_fixed_lpa(st.inset())
        || !is_auto_or_fixed_lpa(min_sz.width)
        || !is_auto_or_fixed_lpa(min_sz.height)
        || !is_auto_or_fixed_lpa(max_sz.width)
        || !is_auto_or_fixed_lpa(max_sz.height)
        || !is_fixed_lp(gap.width)
        || !is_fixed_lp(gap.height)
    {
        return false;
    }
    has_invariant_outer_box(taffy, nodes, idx, n, st)
}

/// Returns `true` when external `El::span_y_of` node `i` (outside `cur..sub_end`) resolves its
/// target inside `cur..sub_end`, matching `Measurement::place_span_y`.
fn span_y_targets_subtree(
    nodes: &[Node],
    key_index: Option<&KeyIndex>,
    i: usize,
    cur: usize,
    sub_end: usize,
) -> bool {
    let Some(parent) = nodes[i].parent() else { return false };
    // `place_span_y` searches only within `parent`'s subtree and skips `i` and its descendants.
    // Because `i` is outside `cur..sub_end`, a target inside `cur..sub_end` is reachable only
    // when `parent` is a strict ancestor of `cur` and `i` is not an ancestor of `cur`.
    if parent >= cur || !is_ancestor_or_eq(nodes, parent, cur) || is_ancestor_or_eq(nodes, i, cur) {
        return false;
    }
    let Some(key) = nodes[i].cold.get().and_then(|c| c.span_y_of.as_deref()) else {
        return false;
    };
    let found = if let Some(ix) = key_index {
        ix.keyed(nodes, key).find(|&j| {
            j > parent
                && is_ancestor_or_eq(nodes, parent, j)
                && j != i
                && !(j > i && is_ancestor_or_eq(nodes, i, j))
        })
    } else {
        if !nodes[cur..sub_end].iter().any(|n| n.key.as_deref() == Some(key)) {
            return false;
        }
        let shadowed = ((parent + 1)..cur).any(|j| {
            is_ancestor_or_eq(nodes, parent, j)
                && j != i
                && !(j > i && is_ancestor_or_eq(nodes, i, j))
                && nodes[j].key.as_deref() == Some(key)
        });
        return !shadowed;
    };
    found.is_some_and(|j| (cur..sub_end).contains(&j))
}

/// Returns `true` when `cur..sub_end` contains any `above` / `span_y_of` / `aspect_fit` node, or
/// when any external `above` overlay (via its anchor or `anchored_in` boundary) or `span_y_of`
/// node outside `cur..sub_end` targets a node inside `cur..sub_end`.
fn subtree_has_layout_dependency(
    nodes: &[Node],
    input_indices: Option<&InputIndices>,
    key_index: Option<&KeyIndex>,
    cur: usize,
    sub_end: usize,
) -> bool {
    if nodes[cur..sub_end].iter().any(|n| {
        n.deferred_offscreen()
            || n.cold.get().is_some_and(|c| {
                c.above.is_some() || c.span_y_of.is_some() || c.aspect_fit.is_some()
            })
    }) {
        return true;
    }
    let range = cur..sub_end;
    let overlay_targets_subtree = |ov: usize, a: &Anchor| -> bool {
        if (!a.backdrop || a.fit)
            && anchor_index_in(nodes, key_index, ov, a).is_some_and(|t| range.contains(&t))
        {
            return true;
        }
        nodes[ov].above_boundary.is_some()
            && boundary_index_live(nodes, key_index, ov, |_| false).is_some_and(|b| range.contains(&b))
    };
    if let Some(indices) = input_indices {
        for &ov in &indices.above_overlays {
            if ov >= nodes.len() || range.contains(&ov) {
                continue;
            }
            if let Some(a) = nodes[ov].above.as_ref()
                && overlay_targets_subtree(ov, a)
            {
                return true;
            }
        }
        if indices.has_backdrop_boundary {
            for (ov, n) in nodes.iter().enumerate() {
                if range.contains(&ov) {
                    continue;
                }
                if let Some(a) = n.cold.get().and_then(|c| c.above.as_ref())
                    && a.backdrop
                    && overlay_targets_subtree(ov, a)
                {
                    return true;
                }
            }
        }
        for &sy in &indices.span_y_nodes {
            if sy >= nodes.len() || range.contains(&sy) {
                continue;
            }
            if span_y_targets_subtree(nodes, key_index, sy, cur, sub_end) {
                return true;
            }
        }
        return false;
    }
    for (i, n) in nodes.iter().enumerate() {
        if range.contains(&i) {
            continue;
        }
        let Some(c) = n.cold.get() else { continue };
        if let Some(a) = c.above.as_ref()
            && overlay_targets_subtree(i, a)
        {
            return true;
        }
        if c.span_y_of.is_some() && span_y_targets_subtree(nodes, key_index, i, cur, sub_end) {
            return true;
        }
    }
    false
}

/// Returns `true` when any `Position::Fixed` descendant inside `cur..sub_end` escapes `cur`
/// because neither `cur` nor an intervening ancestor establishes a fixed containing block
/// (`Contain::LAYOUT` or `Contain::PAINT`). Running `compute_subtree_layout` with `is_root = true`
/// would otherwise resolve that descendant against `cur` instead of its real containing block.
fn subtree_has_escaping_fixed(
    taffy: &LayoutEngine,
    nodes: &[Node],
    cur: usize,
    sub_end: usize,
) -> bool {
    let establishes_cb = |idx: usize| {
        taffy
            .mounted_style(nodes[idx].id.0, nodes[idx].taffy)
            .is_some_and(|st| st.contain().establishes_containing_block())
    };
    if establishes_cb(cur) {
        return false;
    }
    for j in (cur + 1)..sub_end {
        let Some(dst) = taffy.mounted_style(nodes[j].id.0, nodes[j].taffy) else {
            continue;
        };
        if dst.position() != Position::Fixed {
            continue;
        }
        let mut prev = j;
        let mut anc = nodes[j].parent();
        let mut contained = false;
        while let Some(a) = anc {
            if a <= cur || a >= prev {
                break;
            }
            if establishes_cb(a) {
                contained = true;
                break;
            }
            prev = a;
            anc = nodes[a].parent();
        }
        if !contained {
            return true;
        }
    }
    false
}

/// Finds the nearest interior ancestor (`> 0`) whose border-box size is fixed independently of
/// all dirty non-`snap_only` `reflows`, returning `(subroot, sub_end)` when safe to compute
/// layout strictly within that subtree.
#[doc(hidden)] pub fn find_reflow_subroot(
    taffy: &LayoutEngine,
    nodes: &[Node],
    node_index: &NodeIndex,
    input_indices: Option<&InputIndices>,
    key_index: Option<&KeyIndex>,
    scene: &Scene,
    reflows: &[LiveTextReflow],
) -> Option<(usize, usize)> {
    if !taffy.supports_subtree_layout() || nodes.is_empty() {
        return None;
    }
    let exiting_any = !scene.exiting().is_empty();
    let mut lca: Option<usize> = None;
    for r in reflows {
        if r.snap_only {
            continue;
        }
        let Some(&idx) = node_index.get(&r.id) else { continue };
        if idx >= nodes.len()
            || nodes[idx].id != r.id
            || !scene.contains(r.id)
            || (exiting_any && matches!(scene.phase(r.id), Some(PresencePhase::Exiting { .. })))
            || taffy.mounted_node_index(r.id.0) != Some(idx)
        {
            continue;
        }
        lca = Some(match lca {
            None => idx,
            Some(mut cur) => {
                while !is_ancestor_or_eq(nodes, cur, idx) {
                    cur = nodes[cur].parent()?;
                }
                cur
            }
        });
    }
    let mut cur = nodes[lca?].parent()?;
    while cur > 0 {
        if is_independent_ancestor(taffy, nodes, cur) {
            let sub_end = subtree_end(nodes, cur);
            if subtree_has_layout_dependency(nodes, input_indices, key_index, cur, sub_end) {
                return None;
            }
            if !subtree_has_escaping_fixed(taffy, nodes, cur, sub_end) {
                return Some((cur, sub_end));
            }
        }
        cur = nodes[cur].parent()?;
    }
    None
}

/// Clears layout caches along `leaf` and its ancestors up to and including `stop_at`.
#[doc(hidden)] pub fn mark_dirty_up_to(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    leaf: usize,
    stop_at: usize,
) {
    let mut cur = nodes[leaf].parent();
    taffy.mark_dirty_and_ancestors(
        nodes[leaf].taffy,
        std::iter::from_fn(|| {
            let p = cur?;
            if p < stop_at {
                cur = None;
                return None;
            }
            cur = if p == stop_at { None } else { nodes[p].parent() };
            Some(nodes[p].taffy)
        }),
    );
}

/// Clears layout caches across every mounted node in `subroot..sub_end` and unconditionally
/// across every ancestor of `subroot` up to root `0` (without stopping early on
/// `ClearState::AlreadyEmpty`), then stamps every text node in `subroot..sub_end` with a stale
/// `text_epoch` so the caller's full-root fallback cannot reuse cached sizes or layouts from an
/// aborted subtree pass.
#[doc(hidden)] pub fn invalidate_aborted_subtree(
    taffy: &mut LayoutEngine,
    nodes: &mut [Node],
    subroot: usize,
    sub_end: usize,
    cur_text_epoch: u64,
) {
    let end = sub_end.min(nodes.len());
    let start = subroot.min(end);
    let stale_epoch = cur_text_epoch.wrapping_sub(1);
    for (offset, n) in nodes[start..end].iter_mut().enumerate() {
        let idx = start + offset;
        if taffy.mounted_node_index(n.id.0) == Some(idx) {
            taffy.mark_dirty_and_ancestors(n.taffy, std::iter::empty());
        }
        if n.has_text() {
            n.set_text_epoch(stale_epoch);
        }
    }
    let mut prev = subroot;
    let mut cur = nodes.get(subroot).and_then(Node::parent);
    while let Some(p) = cur {
        if p >= prev {
            break;
        }
        let Some(pn) = nodes.get(p) else {
            break;
        };
        if taffy.mounted_node_index(pn.id.0) == Some(p) {
            taffy.mark_dirty_and_ancestors(pn.taffy, std::iter::empty());
        }
        prev = p;
        cur = pn.parent();
    }
}

/// Updates `local`, `target`, and `inset` for descendants of a fixed-size `start` subroot when
/// no anchored overlays or `span_y_of` nodes reside in or target `start..end`.
#[doc(hidden)] pub fn place_subtree(
    taffy: &LayoutEngine,
    nodes: &mut [Node],
    tables: &mut types::NodeTables,
    start: usize,
    end: usize,
) {
    for i in (start + 1)..end {
        let mut l = taffy.box_layout(nodes[i].taffy);
        if let Some(p) = nodes[i]
            .parent()
            .filter(|&p| nodes[p].flow() == Flow::Rtl && nodes[i].pin() == Pin::Flowing)
        {
            l.x = nodes[p].local.w - l.x - l.w;
        }
        if nodes[i].flow() == Flow::Rtl {
            l.inset.swap(0, 2);
        }
        nodes[i].local = MRect::new(l.x, l.y, l.w, l.h);
        let (px, py) = nodes[i]
            .parent()
            .map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
        let x = px + l.x;
        let y = py + l.y;
        nodes[i].target = [x, y, x + l.w, y + l.h];
        tables.set_node_inset(&mut nodes[i], l.inset);
    }
}

/// Selects the layout animation for a node moved by an animated `live_text_reflow` update,
/// matching `apply.rs`'s commit-time rules.
#[doc(hidden)] pub fn reflow_frame_anim(
    nodes: &[Node],
    tables: &types::NodeTables,
    i: usize,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    scene: &Scene,
    scene_rect: MRect,
) -> LayoutAnim {
    let n = &nodes[i];
    if n.instant_changes() {
        return LayoutAnim::INSTANT;
    }
    if n.above.is_some() && !scene.store().is_animating(n.id, prop::FRAME) {
        let was = scene.store().target(n.id, prop::FRAME).or_else(|| scene.get(n.id, prop::FRAME));
        if was.is_some_and(|r| r.w == scene_rect.w && r.h == scene_rect.h) {
            return LayoutAnim::INSTANT;
        }
    }
    let has_virtuals = !virtuals.is_empty();
    let parent_virtual = if has_virtuals {
        n.parent().and_then(|p| virtuals.get(nodes[p].path.as_str()))
    } else {
        None
    };
    let has_parent_virtual = parent_virtual.is_some();
    let parent_uses_growth =
        parent_virtual.is_none_or(crate::el::virtual_list::VirtualList::uses_growth_rows);
    let is_virtual = has_virtuals && virtuals.contains_key(n.path.as_str());
    let row_like = n.in_row() == RowLayout::Snaps
        || n.parent().is_some_and(|p| nodes[p].growth.is_some())
        || has_parent_virtual;
    let stack_row = (n.parent().is_some_and(|p| nodes[p].growth.is_some()) && parent_uses_growth)
        || (is_virtual
            && virtuals
                .get(n.path.as_str())
                .is_none_or(crate::el::virtual_list::VirtualList::uses_growth_rows))
        || n.in_row() == RowLayout::Horizontal;
    let anim_l: rune_motion::Anim = tables.node_motion(n).into();
    let frame_motion = n.frame_motion.as_deref().copied();
    if stack_row {
        if let Some(anim) = frame_motion {
            LayoutAnim::axes(anim, rune_motion::Anim::INSTANT)
        } else {
            let mut la = LayoutAnim::axes(anim_l, rune_motion::Anim::INSTANT);
            if n.width_leads() {
                la = la.width_leads();
            }
            la
        }
    } else if row_like || is_virtual {
        LayoutAnim::INSTANT
    } else if let Some(anim) = frame_motion {
        LayoutAnim::new(anim)
    } else {
        let mut la = LayoutAnim::new(anim_l);
        if let Some((lead, trail)) = n.lead {
            la = la.lead(lead, trail);
        } else if n.width_leads() {
            la = la.width_leads();
        }
        la
    }
}

/// Lands any in-flight `prop::FRAME` spring along `id`'s ancestor chain (and direct children of
/// those ancestors) up to the nearest definite-sized ancestor, used when `LiveText::set_instant`
/// snaps a reflowing label mid-animation.
#[doc(hidden)] pub fn snap_reflow_chain(
    taffy: &LayoutEngine,
    nodes: &[Node],
    node_index: &NodeIndex,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    scene: &mut Scene,
    id: NodeId,
) {
    let Some(&start) = node_index.get(&id) else { return };
    if start >= nodes.len() || nodes[start].id != id || !scene.contains(id) {
        return;
    }
    let land = |scene: &mut Scene, idx: usize| {
        let n = &nodes[idx];
        if n.has_live_rect() || !scene.store().is_animating(n.id, prop::FRAME) {
            return;
        }
        let mut r = n.local;
        if !virtuals.is_empty()
            && let Some(p) = n.parent()
            && let Some(v) = virtuals.get(nodes[p].path.as_str())
            && v.uses_growth_rows()
        {
            r.y = v.scene_y(r.y);
        }
        scene.land_frame(n.id, r);
    };
    land(scene, start);
    let mut cur = nodes[start].parent();
    while let Some(anc) = cur {
        land(scene, anc);
        let end = subtree_end(nodes, anc);
        for j in (anc + 1)..end {
            if nodes[j].parent() == Some(anc) {
                land(scene, j);
            }
        }
        if anc == 0 || is_snap_boundary(taffy, nodes, anc) {
            break;
        }
        cur = nodes[anc].parent();
    }
}
