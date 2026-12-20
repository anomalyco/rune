//! Plain container (`children.len() > MAX_PLAIN_REUSE_CHILDREN`, or any `<= 4`-child container
//! with a nested or `memo` child) flattening and batched sibling recycling.
//!
//! For owned containers, each child is tested by shared reference via
//! [`super::try_reuse_plain_same_slot`] first; only dirty or non-reused children are swapped out
//! with a zero-alloc empty [`El`] and handed back to the iterative driver in [`super::super::iter`].
//! Every reused child subtree stays inside `children` until container exit and is harvested and
//! parked under a single `EL_POOL` borrow.

#![forbid(unsafe_code)]

use super::super::iter::FlattenInput;
use super::super::*;
use super::{
    MatchedPlainRoot, PlainParentCtx, defer_patch, is_plain_container, match_plain_root,
    record_reused_span, take_reused_node, try_reuse_plain_same_slot_owned_with_ctx,
    try_reuse_plain_same_slot_with_ctx,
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

enum PlainContainerChildren<'e> {
    Owned(Vec<El>),
    Borrowed(&'e [El]),
}

impl PlainContainerChildren<'_> {
    #[inline]
    #[doc(hidden)] pub fn len(&self) -> usize {
        match self {
            Self::Owned(v) => v.len(),
            Self::Borrowed(s) => s.len(),
        }
    }
}

enum ChildPoll<'e> {
    Reused((SlotId, bool)),
    Yield(FlattenInput<'e>, bool),
}

#[doc(hidden)] pub struct PlainContainerFrame<'e> {
    matched: MatchedPlainRoot,
    parent_ctx: Option<PlainParentCtx>,
    old_id: NodeId,
    old_taffy: SlotId,
    me: usize,
    vis: Visual,
    style: CompactStyle,
    env: ChildEnv,
    reused_before: usize,
    frozen_before: usize,
    prev_len: usize,
    old_limit: usize,
    kids_start: usize,
    child_mark: Option<usize>,
    all_reused: bool,
    children_dirty: bool,
    j: usize,
    #[doc(hidden)] pub children: PlainContainerChildren<'e>,
    in_flight: (usize, usize, Option<SlotId>),
}

#[allow(clippy::too_many_arguments)]
fn begin_plain_container_body<'e>(
    matched: MatchedPlainRoot,
    key: types::NodeKey,
    handlers: crate::cold::Cold<crate::el::Handlers>,
    role_tag: crate::el::RoleTag,
    vis_flags: crate::el::VisualFlags,
    vis: Visual,
    style: CompactStyle,
    at: Place,
    prev_len: usize,
    kids_start: usize,
    children: PlainContainerChildren<'e>,
    t: &mut FlattenTarget<'_, '_>,
) -> PlainContainerFrame<'e> {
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
        handlers,
        cold: types::NodeColdSlot::default(),
        vis: Visual::default(),
        taffy: old_taffy,
        epoch: 0,
        flags: node_flags,
        parent_idx: types::ParentIdx::from_option(Some(matched.parent_idx)),
        role_tag,
        vis_flags,
        hover_within_idx: matched.hw_idx,
        motion_idx: old_motion_idx,
        geom_flags: types::NodeGeomFlags::ZERO,
        layout_flags: old_layout_flags,
        lang_idx: matched.lang_idx,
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
    let parent_ctx = PlainParentCtx::new(me, env.motion, env.in_row, t);
    let reused_before = t.memo_ctx.reused.len();
    let frozen_before = t.memo_ctx.frozen_applied;
    PlainContainerFrame {
        matched,
        parent_ctx,
        old_id,
        old_taffy,
        me,
        vis,
        style,
        env,
        reused_before,
        frozen_before,
        prev_len,
        old_limit,
        kids_start,
        child_mark: None,
        all_reused: true,
        children_dirty: false,
        j: 0,
        children,
        in_flight: (0, 0, None),
    }
}

impl<'e> PlainContainerFrame<'e> {
    #[doc(hidden)] pub fn record_child(
        &mut self,
        (kid, kid_dirty): (SlotId, bool),
        t: &mut FlattenTarget<'_, '_>,
        plain_kids: &mut Vec<SlotId>,
    ) {
        let j = self.j;
        let (child_node_idx, child_oi, expected_kid_taffy) = self.in_flight;
        self.j = j + 1;
        self.children_dirty |= kid_dirty;
        if self.all_reused {
            if !kid_dirty
                && expected_kid_taffy == Some(kid)
                && t.memo_ctx.old_cursor == child_oi + (t.nodes.len() - child_node_idx)
            {
                plain_kids.push(kid);
            } else {
                self.all_reused = false;
                self.child_mark = Some(t.taffy.begin_children());
                for s in plain_kids.drain(self.kids_start..) {
                    t.taffy.push_child(s);
                }
                t.taffy.push_child(kid);
            }
        } else {
            t.taffy.push_child(kid);
        }
    }

    #[doc(hidden)] pub fn next_child(
        &mut self,
        t: &mut FlattenTarget<'_, '_>,
        plain_kids: &mut Vec<SlotId>,
    ) -> Option<(FlattenInput<'e>, Place, bool)> {
        let total = self.children.len();
        if self.j >= total {
            return None;
        }
        let Some(ctx) = self.parent_ctx else {
            let j = self.j;
            let (child_node_idx, child_oi) = (t.nodes.len(), t.memo_ctx.old_cursor);
            let expected_kid_taffy = (self.all_reused && child_oi < self.old_limit)
                .then(|| {
                    let oc = &t.memo_ctx.old_nodes[child_oi];
                    (!oc.is_moved_stub() && oc.parent() == Some(self.matched.oi)).then_some(oc.taffy)
                })
                .flatten();
            let place = self.env.place(j);
            let input = match &mut self.children {
                PlainContainerChildren::Owned(children) => {
                    FlattenInput::Owned(std::mem::replace(&mut children[j], crate::el()))
                }
                PlainContainerChildren::Borrowed(children) => {
                    let slice = *children;
                    FlattenInput::Borrowed(&slice[j])
                }
            };
            self.in_flight = (child_node_idx, child_oi, expected_kid_taffy);
            return Some((input, place, false));
        };
        let allow_defer_patch = defer_patch::is_allowed();
        while self.j < total {
            let j = self.j;
            let (child_node_idx, child_oi) = (t.nodes.len(), t.memo_ctx.old_cursor);
            let expected_kid_taffy = (self.all_reused && child_oi < self.old_limit)
                .then(|| {
                    let oc = &t.memo_ctx.old_nodes[child_oi];
                    (!oc.is_moved_stub() && oc.parent() == Some(self.matched.oi)).then_some(oc.taffy)
                })
                .flatten();
            let place = self.env.place(j);
            let poll = match &mut self.children {
                PlainContainerChildren::Owned(children) => {
                    let child = &mut children[j];
                    if !is_plain_container(child)
                        && child.cold.plain_instant_motion().is_some()
                        && !child.cold.has_memo()
                    {
                        if let Some(reused) = try_reuse_plain_same_slot_owned_with_ctx(
                            child,
                            j,
                            &ctx,
                            allow_defer_patch,
                            t,
                        ) {
                            ChildPoll::Reused(reused)
                        } else {
                            let owned = std::mem::replace(child, crate::el());
                            ChildPoll::Yield(FlattenInput::Owned(owned), false)
                        }
                    } else {
                        let owned = std::mem::replace(child, crate::el());
                        ChildPoll::Yield(FlattenInput::Owned(owned), true)
                    }
                }
                PlainContainerChildren::Borrowed(children) => {
                    let slice = *children;
                    let child_ref = &slice[j];
                    if !is_plain_container(child_ref)
                        && child_ref.cold.plain_instant_motion().is_some()
                        && !child_ref.cold.has_memo()
                    {
                        if let Some(reused) = try_reuse_plain_same_slot_with_ctx(
                            child_ref,
                            j,
                            &ctx,
                            allow_defer_patch,
                            t,
                        ) {
                            ChildPoll::Reused(reused)
                        } else {
                            ChildPoll::Yield(FlattenInput::Borrowed(child_ref), false)
                        }
                    } else {
                        ChildPoll::Yield(FlattenInput::Borrowed(child_ref), true)
                    }
                }
            };
            self.in_flight = (child_node_idx, child_oi, expected_kid_taffy);
            match poll {
                ChildPoll::Reused(reused) => self.record_child(reused, t, plain_kids),
                ChildPoll::Yield(input, try_plain) => return Some((input, place, try_plain)),
            }
        }
        None
    }

    #[doc(hidden)] pub fn finish(
        self,
        t: &mut FlattenTarget<'_, '_>,
        plain_kids: &mut Vec<SlotId>,
    ) -> (SlotId, bool) {
        let oi = self.matched.oi;
        let subtree_nodes = t.nodes.len() - (self.me + 1);
        let end_oi = oi + 1 + subtree_nodes;
        let can_reuse_root = self.all_reused
            && !self.matched.is_virtual
            && !self.children_dirty
            && t.memo_ctx.frozen_applied == self.frozen_before
            && t.memo_ctx.old_cursor == end_oi
            && t.taffy.can_reuse(self.old_id.0, self.old_taffy)
            && (end_oi == self.old_limit
                || t.memo_ctx.old_nodes[end_oi].parent().is_none_or(|p| p < oi))
            && reused_spans_cover_exact(
                &t.memo_ctx.reused[self.reused_before..],
                self.me + 1,
                oi + 1,
                subtree_nodes,
            );
        let out = if can_reuse_root {
            plain_kids.truncate(self.kids_start);
            let slot = &mut t.memo_ctx.old_nodes[oi];
            t.taffy.reuse_slot(self.old_taffy, self.me as u32);
            t.nodes[self.me] = take_reused_node(slot, self.matched.parent_idx, self.matched.new_vm);
            t.memo_ctx.reused.truncate(self.reused_before);
            record_reused_span(t, &self.matched, self.me, 1 + subtree_nodes);
            (self.old_taffy, false)
        } else {
            let mark = self.child_mark.unwrap_or_else(|| {
                let m = t.taffy.begin_children();
                for s in plain_kids.drain(self.kids_start..) {
                    t.taffy.push_child(s);
                }
                m
            });
            debug_assert!(!t.memo_ctx.old_nodes[oi].is_moved_stub());
            t.nodes[self.me].path = t.memo_ctx.old_nodes[oi].path.clone();
            t.nodes[self.me].vis = self.vis;
            t.nodes[self.me].epoch = crate::runtime::paint::state::next_epoch();
            let (slot, dirty) = t.taffy.sync_node_hinted(
                self.old_id.0,
                Some(self.old_taffy),
                self.me as u32,
                self.style,
                None,
                false,
                mark,
                self.children_dirty,
            );
            t.nodes[self.me].taffy = slot;
            (slot, dirty)
        };
        if let PlainContainerChildren::Owned(children) = self.children {
            crate::el::pool::recycle_children(children);
        }
        t.path_buf.truncate(self.prev_len);
        out
    }
}

/// Begins flattening a plain container (`is_plain_container`) matching `old_nodes[old_cursor]`.
#[inline]
#[doc(hidden)] pub fn begin_plain_container_owned(
    mut el: El,
    at: Place,
    is_virtual: bool,
    kids_start: usize,
    t: &mut FlattenTarget<'_, '_>,
) -> Result<PlainContainerFrame<'static>, El> {
    let Some(matched) = match_plain_root(&el, at, is_virtual, t) else {
        return Err(el);
    };
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, el.key.as_deref(), at.index);
    let key = el.key.take_node_key();
    let handlers = std::mem::take(&mut el.handlers);
    let vis = std::mem::take(&mut el.vis);
    let style = std::mem::take(&mut el.style);
    let children = std::mem::take(&mut el.children);
    Ok(begin_plain_container_body(
        matched,
        key,
        handlers,
        el.role,
        el.vis_flags,
        vis,
        style,
        at,
        prev_len,
        kids_start,
        PlainContainerChildren::Owned(children),
        t,
    ))
}

/// Borrowed `&El` counterpart of [`begin_plain_container_owned`].
#[inline]
#[doc(hidden)] pub fn begin_plain_container_ref<'e>(
    el: &'e El,
    at: Place,
    kids_start: usize,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<PlainContainerFrame<'e>> {
    let matched = match_plain_root(el, at, false, t)?;
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, el.key.as_deref(), at.index);
    Some(begin_plain_container_body(
        matched,
        el.key.to_node_key(),
        el.handlers.clone(),
        el.role,
        el.vis_flags,
        el.vis.clone(),
        el.style.clone(),
        at,
        prev_len,
        kids_start,
        PlainContainerChildren::Borrowed(el.children.as_slice()),
        t,
    ))
}
