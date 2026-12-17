//! Plain `N`-child container (`children.len() > MAX_PLAIN_REUSE_CHILDREN`) flattening and
//! batched sibling recycling.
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

enum PlainContainerChildren<'e> {
    Owned(Vec<El>),
    Borrowed(&'e [El]),
}

impl PlainContainerChildren<'_> {
    #[inline]
    fn len(&self) -> usize {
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

pub(in crate::runtime::commit::flatten) struct PlainContainerFrame<'e> {
    matched: MatchedPlainRoot,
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
    stack_kids: [SlotId; 64],
    overflow_kids: Vec<SlotId>,
    child_mark: Option<usize>,
    all_reused: bool,
    children_dirty: bool,
    j: usize,
    children: PlainContainerChildren<'e>,
    in_flight: (usize, usize, Option<SlotId>),
}

#[allow(clippy::too_many_arguments)]
fn begin_plain_container_body<'e>(
    matched: MatchedPlainRoot,
    key: types::NodeKey,
    role_tag: crate::el::RoleTag,
    vis_flags: crate::el::VisualFlags,
    vis: Visual,
    style: CompactStyle,
    at: Place,
    prev_len: usize,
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
    let reused_before = t.memo_ctx.reused.len();
    let frozen_before = t.memo_ctx.frozen_applied;
    PlainContainerFrame {
        matched,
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
        stack_kids: [SlotId(0); 64],
        overflow_kids: Vec::new(),
        child_mark: None,
        all_reused: true,
        children_dirty: false,
        j: 0,
        children,
        in_flight: (0, 0, None),
    }
}

impl<'e> PlainContainerFrame<'e> {
    pub(in crate::runtime::commit::flatten) fn record_child(
        &mut self,
        (kid, kid_dirty): (SlotId, bool),
        t: &mut FlattenTarget<'_, '_>,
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
                if j < self.stack_kids.len() {
                    self.stack_kids[j] = kid;
                } else {
                    if self.overflow_kids.is_empty() {
                        self.overflow_kids
                            .reserve(self.children.len().saturating_sub(self.stack_kids.len()));
                    }
                    self.overflow_kids.push(kid);
                }
            } else {
                self.all_reused = false;
                self.child_mark = Some(t.taffy.begin_children());
                for &s in &self.stack_kids[..j.min(self.stack_kids.len())] {
                    t.taffy.push_child(s);
                }
                for &s in &self.overflow_kids {
                    t.taffy.push_child(s);
                }
                t.taffy.push_child(kid);
            }
        } else {
            t.taffy.push_child(kid);
        }
    }

    pub(in crate::runtime::commit::flatten) fn next_child(
        &mut self,
        t: &mut FlattenTarget<'_, '_>,
    ) -> Option<(FlattenInput<'e>, Place, bool)> {
        let total = self.children.len();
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
                    let child_ref = &children[j];
                    if child_ref.children.len() <= MAX_PLAIN_REUSE_CHILDREN
                        && child_ref.cold.is_empty()
                        && !child_ref.cold.has_memo()
                    {
                        if let Some(reused) = try_reuse_plain_same_slot(child_ref, place, t) {
                            ChildPoll::Reused(reused)
                        } else {
                            let owned = std::mem::replace(&mut children[j], crate::el());
                            ChildPoll::Yield(FlattenInput::Owned(owned), false)
                        }
                    } else {
                        let owned = std::mem::replace(&mut children[j], crate::el());
                        ChildPoll::Yield(FlattenInput::Owned(owned), true)
                    }
                }
                PlainContainerChildren::Borrowed(children) => {
                    let slice = *children;
                    let child_ref = &slice[j];
                    if child_ref.children.len() <= MAX_PLAIN_REUSE_CHILDREN
                        && child_ref.cold.is_empty()
                        && !child_ref.cold.has_memo()
                    {
                        if let Some(reused) = try_reuse_plain_same_slot(child_ref, place, t) {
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
                ChildPoll::Reused(reused) => self.record_child(reused, t),
                ChildPoll::Yield(input, try_plain) => return Some((input, place, try_plain)),
            }
        }
        None
    }

    pub(in crate::runtime::commit::flatten) fn finish(
        self,
        t: &mut FlattenTarget<'_, '_>,
    ) -> (SlotId, bool) {
        let oi = self.matched.oi;
        let total_children = self.children.len();
        let subtree_nodes = t.nodes.len() - (self.me + 1);
        let end_oi = oi + 1 + subtree_nodes;
        let can_reuse_root = self.all_reused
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
            let slot = &mut t.memo_ctx.old_nodes[oi];
            t.taffy.reuse_slot(self.old_taffy, self.me as u32);
            t.nodes[self.me] = take_reused_node(slot, self.matched.parent_idx, self.matched.new_vm);
            t.memo_ctx.reused.truncate(self.reused_before);
            record_reused_span(t, &self.matched, self.me, 1 + subtree_nodes);
            (self.old_taffy, false)
        } else {
            let mark = self.child_mark.unwrap_or_else(|| {
                let m = t.taffy.begin_children();
                for &s in &self.stack_kids[..total_children.min(self.stack_kids.len())] {
                    t.taffy.push_child(s);
                }
                for &s in &self.overflow_kids {
                    t.taffy.push_child(s);
                }
                m
            });
            debug_assert!(!t.memo_ctx.old_nodes[oi].is_moved_stub());
            t.nodes[self.me].path = t.memo_ctx.old_nodes[oi].path.clone();
            t.nodes[self.me].vis = self.vis;
            t.nodes[self.me].epoch = crate::runtime::paint_keep::next_epoch();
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

/// Begins flattening a plain `N`-child container (`children.len() > MAX_PLAIN_REUSE_CHILDREN`)
/// matching `old_nodes[old_cursor]`.
#[inline]
pub(in crate::runtime::commit::flatten) fn begin_plain_container_owned(
    mut el: El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Result<PlainContainerFrame<'static>, El> {
    let Some(matched) = match_plain_root(&el, at, t) else {
        return Err(el);
    };
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, el.key.as_deref(), at.index);
    let key = el.key.take_node_key();
    let vis = std::mem::take(&mut el.vis);
    let style = std::mem::take(&mut el.style);
    let children = std::mem::take(&mut el.children);
    Ok(begin_plain_container_body(
        matched,
        key,
        el.role,
        el.vis_flags,
        vis,
        style,
        at,
        prev_len,
        PlainContainerChildren::Owned(children),
        t,
    ))
}

/// Borrowed `&El` counterpart of [`begin_plain_container_owned`].
#[inline]
pub(in crate::runtime::commit::flatten) fn begin_plain_container_ref<'e>(
    el: &'e El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<PlainContainerFrame<'e>> {
    let matched = match_plain_root(el, at, t)?;
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, el.key.as_deref(), at.index);
    Some(begin_plain_container_body(
        matched,
        el.key.to_node_key(),
        el.role,
        el.vis_flags,
        el.vis.clone(),
        el.style.clone(),
        at,
        prev_len,
        PlainContainerChildren::Borrowed(el.children.as_slice()),
        t,
    ))
}

#[cfg(test)]
#[path = "container_tests.rs"]
mod container_tests;