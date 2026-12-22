//! Plain container (`children.len() > MAX_PLAIN_REUSE_CHILDREN`, or any `<= 4`-child container
//! with a nested or `memo` child) flattening and batched sibling recycling.
//!
//! For owned containers, each child is tested by shared reference via
//! [`super::try_reuse_plain_same_slot`] first; only dirty or non-reused children are swapped out
//! with a zero-alloc empty [`El`] and handed back to the iterative driver in [`super::super::iter`].
//! Every reused child subtree stays inside `children` until container exit and is harvested and
//! parked under a single `EL_POOL` borrow.

#![forbid(unsafe_code)]

use super::super::iter::{FlattenInput, advance_old_child_cursor};
use super::super::source::DoneNode;
use super::super::*;
use super::{
    MatchedPlainRoot, is_plain_container, match_plain_root, record_plain_reuse_hit,
    touch_reused_plain_slot, try_reuse_plain_same_slot_hint, try_reuse_plain_same_slot_owned_hint,
};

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
    Reused(DoneNode),
    Yield(FlattenInput<'e>, bool, Option<types::NodeSlot>),
}

#[doc(hidden)] pub struct PlainContainerFrame<'e> {
    matched: MatchedPlainRoot,
    old_id: NodeId,
    old_taffy: SlotId,
    me: usize,
    style: CompactStyle,
    env: ChildEnv,
    frozen_before: usize,
    prev_len: usize,
    kids_start: usize,
    #[doc(hidden)] pub child_slots_mark: usize,
    child_mark: Option<usize>,
    all_reused: bool,
    children_dirty: bool,
    node_count: usize,
    j: usize,
    next_old_child: Option<types::NodeSlot>,
    expected_child: Option<types::NodeSlot>,
    #[doc(hidden)] pub children: PlainContainerChildren<'e>,
}

#[allow(clippy::too_many_arguments)]
fn begin_plain_container_body<'e>(
    matched: MatchedPlainRoot,
    style: CompactStyle,
    at: Place,
    prev_len: usize,
    kids_start: usize,
    child_slots_mark: usize,
    children: PlainContainerChildren<'e>,
    t: &FlattenTarget<'_, '_>,
) -> PlainContainerFrame<'e> {
    let me = matched.slot;
    let old_taffy = SlotId(me as u32);
    let old_id = t.tree.node(me).id;
    let parent_is_stack = t.tree.node(matched.parent_idx).growth.is_some();
    let first_child = t.tree.first_present_child(me);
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
    PlainContainerFrame {
        matched,
        old_id,
        old_taffy,
        me,
        style,
        env,
        frozen_before: t.memo_ctx.frozen_applied,
        prev_len,
        kids_start,
        child_slots_mark,
        child_mark: None,
        all_reused: true,
        children_dirty: false,
        node_count: 1,
        j: 0,
        next_old_child: first_child,
        expected_child: first_child,
        children,
    }
}

impl<'e> PlainContainerFrame<'e> {
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[doc(hidden)] pub fn record_child(
        &mut self,
        done: DoneNode,
        t: &mut FlattenTarget<'_, '_>,
        plain_kids: &mut Vec<SlotId>,
        child_slots: &mut Vec<types::NodeSlot>,
    ) {
        let kid_slot = done.slot.0 as usize;
        child_slots.push(kid_slot);
        self.node_count += done.count;
        self.j += 1;
        self.children_dirty |= done.dirty;
        if self.all_reused && done.reused && !done.dirty && self.expected_child == Some(kid_slot) {
            plain_kids.push(done.slot);
            let next = node_prep::next_present_sibling(t.tree, kid_slot);
            self.expected_child = next;
            if self.next_old_child == Some(kid_slot) {
                self.next_old_child = next;
            } else {
                advance_old_child_cursor(t.tree, &mut self.next_old_child, self.me, kid_slot);
            }
            return;
        }
        advance_old_child_cursor(t.tree, &mut self.next_old_child, self.me, kid_slot);
        if self.all_reused {
            self.all_reused = false;
            self.child_mark = Some(t.taffy.begin_children());
            for s in plain_kids.drain(self.kids_start..) {
                t.taffy.push_child(s);
            }
        }
        t.taffy.push_child(done.slot);
    }

    #[doc(hidden)] pub fn next_child(
        &mut self,
        t: &mut FlattenTarget<'_, '_>,
        plain_kids: &mut Vec<SlotId>,
        child_slots: &mut Vec<types::NodeSlot>,
    ) -> Option<(FlattenInput<'e>, Place, bool, Option<types::NodeSlot>)> {
        let total = self.children.len();
        while self.j < total {
            let j = self.j;
            let hint = self.next_old_child;
            let place = self.env.place(j);
            let poll = match &mut self.children {
                PlainContainerChildren::Owned(children) => {
                    let child = &mut children[j];
                    if !is_plain_container(child)
                        && child.cold.plain_instant_motion().is_some()
                        && !child.cold.has_memo()
                    {
                        if let Some(reused) = try_reuse_plain_same_slot_owned_hint(child, place, hint, t) {
                            ChildPoll::Reused(reused)
                        } else {
                            let owned = std::mem::replace(child, crate::el());
                            ChildPoll::Yield(FlattenInput::Owned(owned), false, hint)
                        }
                    } else {
                        let owned = std::mem::replace(child, crate::el());
                        ChildPoll::Yield(FlattenInput::Owned(owned), true, hint)
                    }
                }
                PlainContainerChildren::Borrowed(children) => {
                    let slice = *children;
                    let child_ref = &slice[j];
                    if !is_plain_container(child_ref)
                        && child_ref.cold.plain_instant_motion().is_some()
                        && !child_ref.cold.has_memo()
                    {
                        if let Some(reused) = try_reuse_plain_same_slot_hint(child_ref, place, hint, t) {
                            ChildPoll::Reused(reused)
                        } else {
                            ChildPoll::Yield(FlattenInput::Borrowed(child_ref), false, hint)
                        }
                    } else {
                        ChildPoll::Yield(FlattenInput::Borrowed(child_ref), true, hint)
                    }
                }
            };
            match poll {
                ChildPoll::Reused(reused) => self.record_child(reused, t, plain_kids, child_slots),
                ChildPoll::Yield(input, try_plain, h) => return Some((input, place, try_plain, h)),
            }
        }
        None
    }

    #[doc(hidden)] pub fn finish(
        self,
        t: &mut FlattenTarget<'_, '_>,
        plain_kids: &mut Vec<SlotId>,
        new_children: &[types::NodeSlot],
    ) -> DoneNode {
        let can_reuse_root = self.all_reused
            && !self.matched.is_virtual
            && !self.children_dirty
            && self.expected_child.is_none()
            && t.memo_ctx.frozen_applied == self.frozen_before
            && t.taffy.can_reuse(self.old_id.0, self.old_taffy);
        let out = if can_reuse_root {
            plain_kids.truncate(self.kids_start);
            debug_assert!(
                t.tree
                    .children(self.me)
                    .filter(|&c| t.tree.is_present(c))
                    .eq(new_children.iter().copied())
            );
            t.taffy.reuse_slot(self.old_taffy, self.me as u32);
            touch_reused_plain_slot(t.tree, self.me, self.matched.new_vm, t.undo, t.delta);
            record_plain_reuse_hit();
            DoneNode { slot: self.old_taffy, dirty: false, count: self.node_count, reused: true }
        } else {
            t.tree.replace_children(self.me, new_children, t.undo, t.delta);
            let mark = self.child_mark.unwrap_or_else(|| {
                let m = t.taffy.begin_children();
                for s in plain_kids.drain(self.kids_start..) {
                    t.taffy.push_child(s);
                }
                m
            });
            t.tree.record_node_mutation(self.me, t.undo, Some(t.delta));
            let n = t.tree.node_mut(self.me);
            n.flags.set(types::NodeFlags::REBUILT, true);
            n.flags.set(types::NodeFlags::REPAINTED, true);
            n.set_virtual_mount(self.matched.new_vm);
            n.epoch = crate::runtime::paint::state::next_epoch();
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
            debug_assert_eq!(slot, self.old_taffy);
            DoneNode { slot, dirty, count: self.node_count, reused: false }
        };
        if let PlainContainerChildren::Owned(children) = self.children {
            crate::el::pool::recycle_children(children);
        }
        t.path_buf.truncate(self.prev_len);
        out
    }
}

/// Begins flattening a plain container (`is_plain_container`) matching a live present slot in place.
#[inline]
#[doc(hidden)] pub fn begin_plain_container_owned(
    mut el: El,
    at: Place,
    is_virtual: bool,
    kids_start: usize,
    child_slots_mark: usize,
    hint_slot: Option<types::NodeSlot>,
    t: &mut FlattenTarget<'_, '_>,
) -> Result<PlainContainerFrame<'static>, El> {
    let Some(matched) = match_plain_root(&el, at, is_virtual, hint_slot, t) else {
        return Err(el);
    };
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, el.key.as_deref(), at.index);
    let style = std::mem::take(&mut el.style);
    let children = std::mem::take(&mut el.children);
    Ok(begin_plain_container_body(
        matched,
        style,
        at,
        prev_len,
        kids_start,
        child_slots_mark,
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
    child_slots_mark: usize,
    hint_slot: Option<types::NodeSlot>,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<PlainContainerFrame<'e>> {
    let matched = match_plain_root(el, at, false, hint_slot, t)?;
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, el.key.as_deref(), at.index);
    Some(begin_plain_container_body(
        matched,
        el.style.clone(),
        at,
        prev_len,
        kids_start,
        child_slots_mark,
        PlainContainerChildren::Borrowed(el.children.as_slice()),
        t,
    ))
}
