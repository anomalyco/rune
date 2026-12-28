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
use super::indices::{next_present_in, slot_is_present};
use crate::runtime::anchor::{anchor_index_in_tree, boundary_index_live_tree};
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

/// Returns `true` when `idx` (with mounted style `st`) sits outside Flex/Grid baseline alignment
/// (`AlignItemsKeyword::Baseline` across `align_self`, `justify_self`, `align_items`, and
/// `justify_items`, including `safe`/`unsafe` modifiers) along its ancestor chain up to the root,
/// stopping baseline propagation at `Contain::LAYOUT` or out-of-flow ancestors. When
/// `reject_hidden` is `true`, also returns `false` if any ancestor has `Display::None`. Returns
/// `false` if `idx` or any visited ancestor link is missing, dead/exiting, or unmounted.
#[doc(hidden)] pub fn outside_baseline_alignment(
    taffy: &LayoutEngine,
    nodes: &[Node],
    alive: &[u64],
    idx: usize,
    st: &CompactStyle,
    reject_hidden: bool,
) -> bool {
    if !slot_is_present(nodes, alive, idx) {
        return false;
    }
    let n = &nodes[idx];
    let mut baseline_live = !st.contain().suppresses_baseline() && !st.position().is_out_of_flow();
    if baseline_live
        && (st.align_self().is_some_and(is_baseline) || st.justify_self().is_some_and(is_baseline))
    {
        return false;
    }
    let mut steps = 0usize;
    let mut prev = idx;
    let mut cur = n.parent();
    while let Some(p) = cur {
        if !baseline_live && !reject_hidden {
            break;
        }
        steps += 1;
        if p == prev || steps > nodes.len() || !slot_is_present(nodes, alive, p) {
            return false;
        }
        let pn = &nodes[p];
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
fn has_definite_width_chain(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    mut cur: usize,
    root_slot: usize,
) -> bool {
    for _ in 0..=tree.slot_cap() {
        if !tree.is_present(cur) { return false; }
        let n = tree.node(cur);
        let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else { return false };
        let w = st.size().width.into_raw();
        if w.tag() == CompactLength::LENGTH_TAG && w.value().is_finite() { return true; }
        if w.tag() != CompactLength::PERCENT_TAG || !w.value().is_finite() { return false; }
        if cur == root_slot { return true; }
        let Some(p) = n.parent().filter(|&p| p != cur) else { return false };
        cur = p;
    }
    false
}

fn has_invariant_outer_box(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    idx: usize,
    n: &Node,
    st: &CompactStyle,
    allow_auto_height_row: bool,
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
    let parent_st = match n.parent() {
        Some(p) => {
            if p == idx || !tree.is_present(p) {
                return false;
            }
            let pn = tree.node(p);
            let Some(pst) = taffy.mounted_style(pn.id.0, pn.taffy) else {
                return false;
            };
            Some(pst)
        }
        None => None,
    };
    let bl = taffy.box_layout(n.taffy);
    let width_fixed = matches_definite_length(st.size().width, bl.w);
    let height_fixed = matches_definite_length(st.size().height, bl.h);
    let mut auto_height_row = false;
    if !(width_fixed && height_fixed) {
        let (rw, rh) = (st.size().width.into_raw(), st.size().height.into_raw());
        let is_full_w = rw.tag() == CompactLength::PERCENT_TAG
            && rw.value().is_finite()
            && (rw.value() - 1.0).abs() < 1e-6;
        let is_zero_lpa = |d: LengthPercentageAuto| {
            let r = d.into_raw();
            r.tag() == CompactLength::LENGTH_TAG && r.value() == 0.0
        };
        let margin = st.margin();
        let (Some(root_slot), Some(p), Some(pst)) = (tree.root_slot(), n.parent(), parent_st) else {
            return false;
        };
        // Speculative boundary for non-wrapping horizontal flex rows (e.g. `row().w_full()`)
        // whose dirty live texts are all single-line; `try_run_reflow_subtree` checks
        // `box_shifted` and falls back to full-root layout if the solved height/width changes.
        if !(allow_auto_height_row
            && (width_fixed || (is_full_w && has_definite_width_chain(taffy, tree, p, root_slot)))
            && bl.w.is_finite() && bl.w > 0.0
            && rh.tag() == CompactLength::AUTO_TAG
            && st.display() == Display::Flex
            && matches!(st.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse)
            && st.flex_wrap() == FlexWrap::NoWrap
            && st.flex_grow() == 0.0
            && st.flex_basis().into_raw().tag() == CompactLength::AUTO_TAG
            && is_zero_lpa(margin.left) && is_zero_lpa(margin.right)
            && pst.display() == Display::Flex
            && matches!(pst.flex_direction(), FlexDirection::Column | FlexDirection::ColumnReverse)
            && pst.flex_wrap() == FlexWrap::NoWrap)
        {
            return false;
        }
        auto_height_row = true;
    }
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
    if !auto_height_row
        && st.flex_shrink() != 0.0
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
    outside_baseline_alignment(taffy, tree.slots_slice(), tree.alive_bits(), idx, st, true)
}

#[inline]
fn is_snap_boundary(taffy: &LayoutEngine, tree: &types::TreeState, idx: usize) -> bool {
    if !tree.is_present(idx) {
        return false;
    }
    let n = tree.node(idx);
    let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else {
        return false;
    };
    has_invariant_outer_box(taffy, tree, idx, n, st, false)
}

fn is_independent_ancestor(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    idx: usize,
    allow_auto_height_row: bool,
) -> bool {
    if !tree.is_present(idx) {
        return false;
    }
    let n = tree.node(idx);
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
    has_invariant_outer_box(taffy, tree, idx, n, st, allow_auto_height_row)
}

/// Returns `true` when external `El::span_y_of` node `i` (outside `cur`'s subtree) resolves its
/// target inside `cur`'s subtree, matching `Measurement::place_span_y`.
fn span_y_targets_subtree(
    tree: &types::TreeState,
    key_index: Option<&KeyIndex>,
    i: usize,
    cur: usize,
) -> bool {
    let Some(parent) = tree.parent_of(i) else { return false };
    // `place_span_y` searches only within `parent`'s subtree and skips `i` and its descendants.
    // Because `i` is outside `cur`'s subtree, a target inside `cur`'s subtree is reachable only
    // when `parent` is a strict ancestor of `cur` and `i` is not an ancestor of `cur`.
    if parent == cur || !tree.contains_descendant(parent, cur) || tree.contains_descendant(i, cur) {
        return false;
    }
    let Some(key) = tree.node(i).cold.get().and_then(|c| c.span_y_of.as_deref()) else {
        return false;
    };
    let found = if let Some(ix) = key_index {
        ix.keyed_tree(tree, key).find(|&j| {
            j != parent
                && tree.is_present(j)
                && tree.contains_descendant(parent, j)
                && !tree.contains_descendant(i, j)
        })
    } else {
        let mut cursor = tree.walk_present_from_skip(parent);
        let mut hit = None;
        while let Some(j) = cursor.next() {
            if j == i {
                cursor.skip_subtree(i);
                continue;
            }
            if j != parent && tree.node(j).key.as_deref() == Some(key) {
                hit = Some(j);
                break;
            }
        }
        hit
    };
    found.is_some_and(|j| tree.contains_descendant(cur, j))
}

/// Returns `true` when `cur`'s subtree contains any `above` / `span_y_of` / `aspect_fit` node, or
/// when any external `above` overlay (via its anchor or `anchored_in` boundary) or `span_y_of`
/// node outside `cur`'s subtree targets a node inside `cur`'s subtree.
fn subtree_has_layout_dependency(
    tree: &types::TreeState,
    input_indices: Option<&InputIndices>,
    key_index: Option<&KeyIndex>,
    cur: usize,
) -> bool {
    if tree.walk_present_from(cur).any(|s| {
        let n = tree.node(s);
        n.deferred_offscreen()
            || n.cold.get().is_some_and(|c| {
                c.above.is_some() || c.span_y_of.is_some() || c.aspect_fit.is_some() || c.contents
            })
    }) {
        return true;
    }
    let in_sub = |s: usize| tree.contains_descendant(cur, s);
    let overlay_targets_subtree = |ov: usize, a: &Anchor| -> bool {
        if (!a.backdrop || a.fit)
            && anchor_index_in_tree(tree, key_index, ov, a)
                .is_some_and(|t| tree.is_present(t) && in_sub(t))
        {
            return true;
        }
        tree.node(ov).above_boundary.is_some()
            && boundary_index_live_tree(tree, key_index, ov, |_| false)
                .is_some_and(|b| tree.is_present(b) && in_sub(b))
    };
    if let Some(indices) = input_indices {
        for &ov in &indices.above_overlays {
            if !tree.is_present(ov) || in_sub(ov) {
                continue;
            }
            if let Some(a) = tree.node(ov).above.as_ref()
                && overlay_targets_subtree(ov, a)
            {
                return true;
            }
        }
        if indices.has_backdrop_boundary {
            for (ov, n) in tree.walk_present_nodes() {
                if in_sub(ov) {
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
            if !tree.is_present(sy) || in_sub(sy) {
                continue;
            }
            if span_y_targets_subtree(tree, key_index, sy, cur) {
                return true;
            }
        }
        return false;
    }
    for (i, n) in tree.walk_present_nodes() {
        if in_sub(i) {
            continue;
        }
        let Some(c) = n.cold.get() else { continue };
        if let Some(a) = c.above.as_ref()
            && overlay_targets_subtree(i, a)
        {
            return true;
        }
        if c.span_y_of.is_some() && span_y_targets_subtree(tree, key_index, i, cur) {
            return true;
        }
    }
    false
}

/// Returns `true` when any `Position::Fixed` descendant inside `cur`'s subtree escapes `cur`
/// because neither `cur` nor an intervening ancestor establishes a fixed containing block
/// (`Contain::LAYOUT` or `Contain::PAINT`). Running `compute_subtree_layout` with `is_root = true`
/// would otherwise resolve that descendant against `cur` instead of its real containing block.
fn subtree_has_escaping_fixed(taffy: &LayoutEngine, tree: &types::TreeState, cur: usize) -> bool {
    let establishes_cb = |idx: usize| {
        let n = tree.node(idx);
        taffy
            .mounted_style(n.id.0, n.taffy)
            .is_some_and(|st| st.contain().establishes_containing_block())
    };
    if establishes_cb(cur) {
        return false;
    }
    let limit = tree.slot_cap();
    for j in tree.walk_present_from(cur).skip(1) {
        let jn = tree.node(j);
        let Some(dst) = taffy.mounted_style(jn.id.0, jn.taffy) else {
            continue;
        };
        if dst.position() != Position::Fixed {
            continue;
        }
        let mut steps = 0usize;
        let mut prev = j;
        let mut anc = jn.parent();
        let mut contained = false;
        while let Some(a) = anc {
            steps += 1;
            if a == cur || a == prev || steps > limit || !tree.is_present(a) {
                break;
            }
            if establishes_cb(a) {
                contained = true;
                break;
            }
            prev = a;
            anc = tree.parent_of(a);
        }
        if !contained {
            return true;
        }
    }
    false
}

/// Finds the nearest interior ancestor (`!= root_slot`) whose border-box size is fixed
/// independently of all dirty non-`snap_only` `reflows`, returning its slot when safe to compute
/// layout strictly within that subtree.
#[doc(hidden)] pub fn find_reflow_subroot(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    input_indices: Option<&InputIndices>,
    key_index: Option<&KeyIndex>,
    scene: &Scene,
    reflows: &[LiveTextReflow],
) -> Option<usize> {
    if !taffy.supports_subtree_layout() || tree.present_count() == 0 || !tree.topo_is_synced() {
        return None;
    }
    let root_slot = tree.root_slot().filter(|&r| tree.is_present(r))?;
    let exiting_any = !scene.exiting().is_empty();
    let mut lca: Option<usize> = None;
    let mut all_single_line = true;
    for r in reflows {
        if r.snap_only {
            continue;
        }
        let Some(idx) = tree.slot_of_id(r.id) else { continue };
        if !tree.is_present(idx)
            || tree.node(idx).id != r.id
            || !scene_access::contains_at(tree, scene, idx, r.id)
            || (exiting_any && scene_access::is_exiting_phase_at(scene, idx, r.id))
            || taffy.mounted_node_index(r.id.0) != Some(idx)
        {
            continue;
        }
        all_single_line &= tree.node(idx).text_spec().is_some_and(|t| !t.wrap);
        lca = Some(match lca {
            None => idx,
            Some(mut cur) => {
                while !tree.contains_descendant(cur, idx) {
                    cur = tree.parent_of(cur)?;
                }
                cur
            }
        });
    }
    let limit = tree.slot_cap();
    let mut steps = 0usize;
    let mut cur = tree.parent_of(lca?)?;
    while cur != root_slot {
        steps += 1;
        if steps > limit {
            return None;
        }
        if is_independent_ancestor(taffy, tree, cur, all_single_line) {
            if subtree_has_layout_dependency(tree, input_indices, key_index, cur) {
                return None;
            }
            if !subtree_has_escaping_fixed(taffy, tree, cur) {
                return Some(cur);
            }
        }
        cur = tree.parent_of(cur)?;
    }
    None
}

/// Clears layout caches along `leaf` and its ancestors up to and including `stop_at`.
#[doc(hidden)] pub fn mark_dirty_up_to(
    taffy: &mut LayoutEngine,
    tree: &types::TreeState,
    leaf: usize,
    stop_at: usize,
) {
    let mut cur = if leaf == stop_at { None } else { tree.parent_of(leaf) };
    let mut steps = 0usize;
    let limit = tree.slot_cap();
    taffy.mark_dirty_and_ancestors(
        tree.node(leaf).taffy,
        std::iter::from_fn(|| {
            let p = cur?;
            steps += 1;
            if steps > limit || !tree.is_present(p) {
                cur = None;
                return None;
            }
            cur = if p == stop_at { None } else { tree.parent_of(p) };
            Some(tree.node(p).taffy)
        }),
    );
}

/// Clears layout caches across every mounted present node in `subroot`'s subtree and
/// unconditionally across every ancestor of `subroot` up to the root (without stopping early on
/// `ClearState::AlreadyEmpty`), then stamps every text node in `subroot`'s subtree with a stale
/// `text_epoch` so the caller's full-root fallback cannot reuse cached sizes or layouts from an
/// aborted subtree pass.
#[doc(hidden)] pub fn invalidate_aborted_subtree(
    taffy: &mut LayoutEngine,
    tree: &mut types::TreeState,
    subroot: usize,
    cur_text_epoch: u64,
) {
    if !tree.is_present(subroot) {
        return;
    }
    let stale_epoch = cur_text_epoch.wrapping_sub(1);
    let limit = tree.slot_cap();
    let types::TreeLayoutMut { nodes, topo, alive, .. } = tree.split_layout_mut();
    let mut cur = Some(subroot);
    while let Some(idx) = cur {
        cur = next_present_in(nodes, topo, subroot, idx);
        let n = &mut nodes[idx];
        if taffy.mounted_node_index(n.id.0) == Some(idx) {
            taffy.mark_dirty_and_ancestors(n.taffy, std::iter::empty());
        }
        if n.has_text() {
            n.set_text_epoch(stale_epoch);
        }
    }
    let mut steps = 0usize;
    let mut prev = subroot;
    let mut anc = nodes[subroot].parent();
    while let Some(p) = anc {
        steps += 1;
        if p == prev || steps > limit || !slot_is_present(nodes, alive, p) {
            break;
        }
        let pn = &nodes[p];
        if taffy.mounted_node_index(pn.id.0) == Some(p) {
            taffy.mark_dirty_and_ancestors(pn.taffy, std::iter::empty());
        }
        prev = p;
        anc = pn.parent();
    }
}

/// Updates `local`, `target`, and `inset` for present descendants of a fixed-size `start` subroot
/// when no anchored overlays or `span_y_of` nodes reside in or target `start`'s subtree.
#[doc(hidden)] pub fn place_subtree(taffy: &LayoutEngine, tree: &mut types::TreeState, start: usize) {
    if !tree.is_present(start) {
        return;
    }
    tree.ensure_origins();
    let types::TreeLayoutMut { nodes, topo, local_overrides, root_origins, .. } = tree.split_layout_mut();
    let mut cur = next_present_in(nodes, topo, start, start);
    while let Some(i) = cur {
        cur = next_present_in(nodes, topo, start, i);
        let mut l = taffy.box_layout(nodes[i].taffy);
        let rtl_parent = nodes[i]
            .parent()
            .is_some_and(|p| nodes[p].flow() == Flow::Rtl && nodes[i].pin() == Pin::Flowing);
        if rtl_parent && let Some(p) = nodes[i].parent() {
            l.x = types::NodeGeom::with_overrides(taffy, local_overrides).w(&nodes[p]) - l.x - l.w;
        }
        types::set_placed_geom(local_overrides, &mut nodes[i], rtl_parent);
        let [px, py] = nodes[i].parent().map_or([0.0, 0.0], |p| root_origins[p]);
        root_origins[i] = [px + l.x, py + l.y];
    }
}

/// Selects the layout animation for a node moved by an animated `live_text_reflow` update,
/// matching `apply.rs`'s commit-time rules.
#[doc(hidden)] pub fn reflow_frame_anim(
    tree: &types::TreeState,
    i: usize,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    scene: &Scene,
    scene_rect: MRect,
) -> LayoutAnim {
    let n = tree.node(i);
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
        n.parent().and_then(|p| virtuals.get(tree.node(p).path.as_str()))
    } else {
        None
    };
    let has_parent_virtual = parent_virtual.is_some();
    let parent_uses_growth =
        parent_virtual.is_none_or(crate::el::virtual_list::VirtualList::uses_growth_rows);
    let is_virtual = has_virtuals && virtuals.contains_key(n.path.as_str());
    let row_like = n.in_row() == RowLayout::Snaps
        || n.parent().is_some_and(|p| tree.node(p).growth.is_some())
        || has_parent_virtual;
    let stack_row = (n.parent().is_some_and(|p| tree.node(p).growth.is_some()) && parent_uses_growth)
        || (is_virtual
            && virtuals
                .get(n.path.as_str())
                .is_none_or(crate::el::virtual_list::VirtualList::uses_growth_rows))
        || n.in_row() == RowLayout::Horizontal;
    let anim_l: rune_motion::Anim = tree.tables.node_motion(n).into();
    let frame_motion = n.frame_motion();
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
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    scene: &mut Scene,
    id: NodeId,
) {
    let Some(start) = tree.slot_of_id(id) else { return };
    if !tree.is_present(start) || tree.node(start).id != id || !scene_access::contains_at(tree, scene, start, id) {
        return;
    }
    let land = |scene: &mut Scene, idx: usize| {
        let n = tree.node(idx);
        if n.has_live_rect() || !scene.store().is_animating(n.id, prop::FRAME) {
            return;
        }
        let mut r = geom.local_tree(tree, idx);
        if !virtuals.is_empty()
            && let Some(p) = n.parent()
            && let Some(v) = virtuals.get(tree.node(p).path.as_str())
            && v.uses_growth_rows()
        {
            r.y = v.scene_y(r.y);
        }
        scene.land_frame(n.id, r);
    };
    land(scene, start);
    let root_slot = tree.root_slot();
    let synced = tree.topo_is_synced();
    let limit = tree.slot_cap();
    let mut steps = 0usize;
    let mut cur = tree.parent_of(start);
    while let Some(anc) = cur {
        steps += 1;
        if steps > limit || !tree.is_present(anc) {
            break;
        }
        land(scene, anc);
        if synced {
            for j in tree.children(anc) {
                if tree.is_present(j) {
                    land(scene, j);
                }
            }
        } else {
            for (j, n) in tree.iter_present_slot_nodes() {
                if n.parent() == Some(anc) {
                    land(scene, j);
                }
            }
        }
        if Some(anc) == root_slot || is_snap_boundary(taffy, tree, anc) {
            break;
        }
        cur = tree.parent_of(anc);
    }
}
