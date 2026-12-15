//! Plain `N`-child container (`children.len() > MAX_PLAIN_REUSE_CHILDREN`) flattening and
//! batched sibling recycling.
//!
//! For owned containers, each child is tested by shared reference via
//! [`super::try_reuse_plain_same_slot`] first; only dirty or non-reused children are swapped out
//! with a zero-alloc empty [`El`] and handed to `flatten_owned`. Every reused child subtree stays
//! inside `children` until container exit and is harvested + parked under a single `EL_POOL`
//! borrow.

#![forbid(unsafe_code)]

use super::super::*;
use super::{
    MAX_PLAIN_REUSE_CHILDREN, MatchedPlainRoot, match_plain_root, record_reused_span,
    take_reused_node, try_reuse_plain_same_slot,
};

#[inline]
fn reused_spans_cover_exact(
    spans: &[memo_reuse::ReusedSpan],
    mut cur_new: usize,
    mut cur_old: usize,
    len: usize,
) -> bool {
    let target_new = cur_new + len;
    for s in spans {
        if !s.same_path || !s.moved || s.new_start != cur_new || s.old_start != cur_old {
            return false;
        }
        cur_new += s.len;
        cur_old += s.len;
    }
    cur_new == target_new
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn flatten_plain_container_body<F>(
    matched: MatchedPlainRoot,
    key: types::NodeKey,
    role_tag: crate::el::RoleTag,
    vis_flags: crate::el::VisualFlags,
    vis: Visual,
    style: CompactStyle,
    at: Place,
    total_children: usize,
    mut flatten_child_at: F,
    t: &mut FlattenTarget<'_, '_>,
) -> (SlotId, bool)
where
    F: FnMut(usize, Place, &mut FlattenTarget<'_, '_>) -> (SlotId, bool),
{
    let oi = matched.oi;
    let old_limit = t.memo_ctx.old_present_len.min(t.memo_ctx.old_nodes.len());
    let (old_id, old_taffy, old_motion_idx, old_layout_flags) = {
        let r = &t.memo_ctx.old_nodes[oi];
        (r.id, r.taffy, r.motion_idx, r.layout_flags)
    };
    let parent_is_stack = t.nodes[matched.parent_idx].growth.is_some();
    let me = t.nodes.len();
    let mut node_flags = matched.root_flags;
    node_flags.set(types::NodeFlags::VIRTUAL_MOUNT, matched.new_vm);
    node_flags.set(types::NodeFlags::REBUILT, true);
    node_flags.set(types::NodeFlags::REPAINTED, true);
    types::reserve_quarter_octave(t.nodes, 1);
    t.nodes.push(Node {
        id: old_id,
        path: types::NodePath::empty(),
        key,
        handlers: crate::cold::Cold::default(),
        cold: types::NodeColdSlot::default(),
        vis: Visual::default(),
        target: [0.0; 4],
        local: MRect::ZERO,
        taffy: old_taffy,
        epoch: 0,
        flags: node_flags,
        parent_idx: types::ParentIdx::from_option(Some(matched.parent_idx)),
        role_tag,
        vis_flags,
        hover_within_idx: matched.hw_idx,
        motion_idx: old_motion_idx,
        inset_idx: types::NodeTables::ZERO_INSET,
        layout_flags: old_layout_flags,
    });
    t.memo_ctx.old_cursor = oi + 1;
    let env = ChildEnv {
        me,
        motion: at.motion,
        in_row: match at.in_row {
            RowLayout::Free if parent_is_stack => RowLayout::Snaps,
            r => r,
        },
        row: matches!(
            style.flex_direction(),
            FlexDirection::Row | FlexDirection::RowReverse
        ),
        sx: None,
        attach_taffy: false,
    };
    let reused_before = t.memo_ctx.reused.len();
    let frozen_before = t.memo_ctx.frozen_applied;
    let mut stack_kids = [SlotId(0); 64];
    let mut overflow_kids: Vec<SlotId> = Vec::new();
    let mut child_mark: Option<usize> = None;
    let mut all_reused = true;
    let mut children_dirty = false;
    for j in 0..total_children {
        let (child_node_idx, child_oi) = (t.nodes.len(), t.memo_ctx.old_cursor);
        let expected_kid_taffy = (all_reused && child_oi < old_limit)
            .then(|| {
                let oc = &t.memo_ctx.old_nodes[child_oi];
                (!oc.is_moved_stub() && oc.parent() == Some(oi)).then_some(oc.taffy)
            })
            .flatten();
        let (kid, kid_dirty) = flatten_child_at(j, env.place(j), t);
        children_dirty |= kid_dirty;
        if all_reused {
            if !kid_dirty
                && expected_kid_taffy == Some(kid)
                && t.memo_ctx.old_cursor == child_oi + (t.nodes.len() - child_node_idx)
            {
                if j < stack_kids.len() {
                    stack_kids[j] = kid;
                } else {
                    if overflow_kids.is_empty() {
                        overflow_kids.reserve(total_children.saturating_sub(stack_kids.len()));
                    }
                    overflow_kids.push(kid);
                }
            } else {
                all_reused = false;
                child_mark = Some(t.taffy.begin_children());
                for &s in &stack_kids[..j.min(stack_kids.len())] {
                    t.taffy.push_child(s);
                }
                for &s in &overflow_kids {
                    t.taffy.push_child(s);
                }
                t.taffy.push_child(kid);
            }
        } else {
            t.taffy.push_child(kid);
        }
    }
    let subtree_nodes = t.nodes.len() - (me + 1);
    let end_oi = oi + 1 + subtree_nodes;
    let can_reuse_root = all_reused
        && !children_dirty
        && t.memo_ctx.frozen_applied == frozen_before
        && t.memo_ctx.old_cursor == end_oi
        && t.taffy.can_reuse(old_id.0, old_taffy)
        && (end_oi == old_limit || t.memo_ctx.old_nodes[end_oi].parent().is_none_or(|p| p < oi))
        && reused_spans_cover_exact(
            &t.memo_ctx.reused[reused_before..],
            me + 1,
            oi + 1,
            subtree_nodes,
        );
    if can_reuse_root {
        let slot = &mut t.memo_ctx.old_nodes[oi];
        t.taffy.reuse_slot(old_taffy, me as u32);
        t.nodes[me] = take_reused_node(slot, matched.parent_idx, matched.new_vm);
        t.memo_ctx.reused.truncate(reused_before);
        record_reused_span(t, &matched, me, 1 + subtree_nodes);
        return (old_taffy, false);
    }
    let mark = child_mark.unwrap_or_else(|| {
        let m = t.taffy.begin_children();
        for &s in &stack_kids[..total_children.min(stack_kids.len())] {
            t.taffy.push_child(s);
        }
        for &s in &overflow_kids {
            t.taffy.push_child(s);
        }
        m
    });
    debug_assert!(!t.memo_ctx.old_nodes[oi].is_moved_stub());
    t.nodes[me].path = t.memo_ctx.old_nodes[oi].path.clone();
    t.nodes[me].vis = vis;
    t.nodes[me].epoch = crate::runtime::paint_keep::next_epoch();
    let (slot, dirty) = t.taffy.sync_node_hinted(
        old_id.0,
        Some(old_taffy),
        me as u32,
        style,
        None,
        false,
        mark,
        children_dirty,
    );
    t.nodes[me].taffy = slot;
    (slot, dirty)
}

/// Flattens a plain `N`-child container (`children.len() > MAX_PLAIN_REUSE_CHILDREN`) matching
/// `old_nodes[old_cursor]`. Tests each child by shared reference with [`try_reuse_plain_same_slot`]
/// first so unchanged siblings stay inside `children` and recycle together in one `EL_POOL`
/// borrow at container exit; only dirty/non-reused siblings are swapped out into `flatten_owned`.
#[inline]
pub(in crate::runtime::commit::flatten) fn try_flatten_plain_container_owned(
    mut el: El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Result<(SlotId, bool), El> {
    let Some(matched) = match_plain_root(&el, at, t) else {
        return Err(el);
    };
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, el.key.as_deref(), at.index);
    let key = el.key.take_node_key();
    let vis = std::mem::take(&mut el.vis);
    let style = std::mem::take(&mut el.style);
    let mut children = std::mem::take(&mut el.children);
    let total_children = children.len();
    let out = flatten_plain_container_body(
        matched,
        key,
        el.role,
        el.vis_flags,
        vis,
        style,
        at,
        total_children,
        |j, place, t| {
            let child_ref = &children[j];
            if child_ref.children.len() <= MAX_PLAIN_REUSE_CHILDREN
                && child_ref.cold.is_empty()
                && !child_ref.cold.has_memo()
            {
                if let Some(reused) = try_reuse_plain_same_slot(child_ref, place, t) {
                    return reused;
                }
                let owned = std::mem::replace(&mut children[j], crate::el());
                return super::super::flatten_owned_after_plain_miss(owned, place, t);
            }
            let owned = std::mem::replace(&mut children[j], crate::el());
            super::super::flatten_owned(owned, place, t)
        },
        t,
    );
    crate::el::pool::recycle_children(children);
    t.path_buf.truncate(prev_len);
    Ok(out)
}

/// Borrowed `&El` counterpart of [`try_flatten_plain_container_owned`].
#[inline]
pub(in crate::runtime::commit::flatten) fn try_flatten_plain_container_ref(
    el: &El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(SlotId, bool)> {
    let matched = match_plain_root(el, at, t)?;
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, el.key.as_deref(), at.index);
    let out = flatten_plain_container_body(
        matched,
        el.key.to_node_key(),
        el.role,
        el.vis_flags,
        el.vis.clone(),
        el.style.clone(),
        at,
        el.children.len(),
        |j, place, t| {
            let child_ref = &el.children[j];
            if child_ref.children.len() <= MAX_PLAIN_REUSE_CHILDREN
                && child_ref.cold.is_empty()
                && !child_ref.cold.has_memo()
            {
                if let Some(reused) = try_reuse_plain_same_slot(child_ref, place, t) {
                    return reused;
                }
                return super::super::flatten_ref_after_plain_miss(child_ref, place, t);
            }
            super::super::flatten_ref(child_ref, place, t)
        },
        t,
    );
    t.path_buf.truncate(prev_len);
    Some(out)
}

#[cfg(test)]
#[path = "container_tests.rs"]
mod container_tests;
