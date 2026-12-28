//! Plain container (`children.len() > MAX_PLAIN_REUSE_CHILDREN`, or any `<= 4`-child container
//! with a nested or `memo` child) flattening and batched sibling recycling.
//!
//! For owned containers, each child is tested by shared reference via
//! [`super::try_reuse_plain_in_container_owned`] using hoisted parent/frame state first; only
//! dirty or non-reused children are swapped out with a zero-alloc empty [`El`] and handed back to
//! the iterative driver in [`super::super::iter`]. Contiguous recycled identity slots are buffered
//! in [`ReuseRun`] and flushed before any `path_ids` fallback, child yield, or container exit.

#![forbid(unsafe_code)]

use super::super::iter::{FlattenInput, advance_old_child_cursor};
use super::super::source::DoneNode;
use super::super::*;
use super::{
    MAX_PLAIN_REUSE_CHILDREN, MatchedPlainRoot, PendingUndoGuard, PlainChildCtx, ReuseRun,
    match_plain_root, record_plain_reuse_hit, slot_needs_touch, touch_reused_plain_slot,
    try_reuse_plain_in_container_owned, try_reuse_plain_in_container_ref,
};

enum PlainContainerChildren<'e> {
    Owned(Vec<El>),
    Borrowed(&'e [El]),
}

/// Classifies a direct child of a plain container in one pass over its `cold` slot and `children`:
/// - `Some(Ok(bits))`: plain leaf or 1-level row with packed instant-motion `inline_cold_bits`.
/// - `Some(Err(()))`: text node with children (cannot plain-reuse inline or open a plain container).
/// - `None`: non-plain, memoized, or nested plain/virtual container (yield with `try_plain = true`).
#[inline(always)]
fn classify_plain_child(child: &El) -> Option<Result<u8, ()>> {
    let (f, o) = child.cold.plain_instant_motion()?;
    let len = child.children.len();
    if child.text.is_some() {
        return Some(if len == 0 {
            Ok(types::NodeLayoutFlags::encode_instant_motion(f, o))
        } else {
            Err(())
        });
    }
    let flat = match len {
        0 => true,
        1 => {
            let c0 = &child.children[0];
            c0.children.is_empty() && !c0.cold.has_memo()
        }
        2..=MAX_PLAIN_REUSE_CHILDREN => child
            .children
            .iter()
            .all(|c| c.children.is_empty() && !c.cold.has_memo()),
        _ => false,
    };
    flat.then(|| Ok(types::NodeLayoutFlags::encode_instant_motion(f, o)))
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn record_reused_inline(
    me: usize,
    kids_start: usize,
    all_reused: &mut bool,
    child_mark: &mut Option<usize>,
    node_count: &mut usize,
    j: &mut usize,
    next_old_child: &mut Option<types::NodeSlot>,
    expected_child: &mut Option<types::NodeSlot>,
    reused: DoneNode,
    t: &mut FlattenTarget<'_, '_>,
    plain_kids: &mut Vec<SlotId>,
    child_slots: &mut Vec<types::NodeSlot>,
) {
    let kid_slot = reused.slot.0 as usize;
    child_slots.push(kid_slot);
    *node_count += reused.count;
    *j += 1;
    if *all_reused && *expected_child == Some(kid_slot) {
        plain_kids.push(reused.slot);
        let next = node_prep::next_present_sibling(t.tree, kid_slot);
        *expected_child = next;
        if *next_old_child == Some(kid_slot) {
            *next_old_child = next;
        } else {
            advance_old_child_cursor(t.tree, next_old_child, me, kid_slot);
        }
    } else {
        record_non_contiguous(
            me, kids_start, all_reused, child_mark, next_old_child,
            reused.slot, kid_slot, t, plain_kids,
        );
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn record_non_contiguous(
    me: usize,
    kids_start: usize,
    all_reused: &mut bool,
    child_mark: &mut Option<usize>,
    next_old_child: &mut Option<types::NodeSlot>,
    slot: SlotId,
    kid_slot: types::NodeSlot,
    t: &mut FlattenTarget<'_, '_>,
    plain_kids: &mut Vec<SlotId>,
) {
    advance_old_child_cursor(t.tree, next_old_child, me, kid_slot);
    if *all_reused {
        *all_reused = false;
        *child_mark = Some(t.taffy.begin_children());
        for s in plain_kids.drain(kids_start..) {
            push_layout_slot(t.tree, t.taffy, s);
        }
    }
    push_layout_slot(t.tree, t.taffy, slot);
}

#[doc(hidden)] pub struct PlainContainerFrame<'e> {
    matched: MatchedPlainRoot,
    old_id: NodeId,
    old_taffy: SlotId,
    me: usize,
    style: CompactStyle,
    env: ChildEnv,
    child_ctx: Option<PlainChildCtx>,
    reuse_run: ReuseRun,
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
    let me_node = t.tree.node(me);
    let old_id = me_node.id;
    let parent_is_stack = t.tree.node(matched.parent_idx).growth.is_some();
    let first_child = t.tree.first_present_child(me);
    let in_row = match at.in_row {
        RowLayout::Free if parent_is_stack => RowLayout::Snaps,
        r => r,
    };
    let child_ctx = PlainChildCtx::new(
        me,
        me_node,
        in_row,
        at.motion,
        t.scale.to_bits(),
        t.memo_ctx.foreground,
        PlainChildCtx::read_allow_defer_patch(),
        t.taffy.is_full_flattening(),
    );
    let env = ChildEnv {
        me,
        motion: at.motion,
        in_row,
        row: matches!(style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse),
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
        child_ctx,
        reuse_run: ReuseRun::default(),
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
        record_non_contiguous(
            self.me, self.kids_start, &mut self.all_reused, &mut self.child_mark,
            &mut self.next_old_child, done.slot, kid_slot, t, plain_kids,
        );
    }

    #[doc(hidden)] pub fn next_child(
        &mut self,
        t: &mut FlattenTarget<'_, '_>,
        plain_kids: &mut Vec<SlotId>,
        child_slots: &mut Vec<types::NodeSlot>,
    ) -> Option<(FlattenInput<'e>, Place, bool, Option<types::NodeSlot>)> {
        let PlainContainerFrame {
            me, env, child_ctx, reuse_run, kids_start, child_mark, all_reused,
            node_count, j, next_old_child, expected_child, children, ..
        } = self;
        let me = *me;
        let kids_start = *kids_start;
        let env = *env;
        let Some(ctx) = *child_ctx else {
            let idx = *j;
            let hint = *next_old_child;
            let input = match children {
                PlainContainerChildren::Owned(v) if idx < v.len() => {
                    FlattenInput::Owned(std::mem::replace(&mut v[idx], crate::el()))
                }
                PlainContainerChildren::Borrowed(s) if idx < s.len() => {
                    FlattenInput::Borrowed(&s[idx])
                }
                _ => return None,
            };
            return Some((input, env.place(idx), false, hint));
        };
        let children = match children {
            PlainContainerChildren::Owned(children) => children,
            PlainContainerChildren::Borrowed(_) => {
                return self.next_child_borrowed(ctx, t, plain_kids, child_slots);
            }
        };
        let mut run = *reuse_run;
        let mut patch_undo = PendingUndoGuard::new();
        while *j < children.len() {
            let idx = *j;
            let hint = *next_old_child;
            let child = &mut children[idx];
            let try_plain = match classify_plain_child(child) {
                Some(Ok(bits)) => {
                    if let Some(reused) = try_reuse_plain_in_container_owned(
                        child, idx, hint, bits, &ctx, &mut run, &mut patch_undo, t,
                    ) {
                        record_reused_inline(
                            me, kids_start, all_reused, child_mark, node_count, j,
                            next_old_child, expected_child, reused, t, plain_kids, child_slots,
                        );
                        continue;
                    }
                    false
                }
                Some(Err(())) => false,
                None => true,
            };
            run.flush(t.taffy);
            *reuse_run = ReuseRun::default();
            let owned = std::mem::replace(child, crate::el());
            return Some((FlattenInput::Owned(owned), env.place(idx), try_plain, hint));
        }
        *reuse_run = run;
        None
    }

    #[inline(never)]
    fn next_child_borrowed(
        &mut self,
        ctx: PlainChildCtx,
        t: &mut FlattenTarget<'_, '_>,
        plain_kids: &mut Vec<SlotId>,
        child_slots: &mut Vec<types::NodeSlot>,
    ) -> Option<(FlattenInput<'e>, Place, bool, Option<types::NodeSlot>)> {
        let PlainContainerFrame {
            me, env, reuse_run, kids_start, child_mark, all_reused,
            node_count, j, next_old_child, expected_child, children, ..
        } = self;
        let PlainContainerChildren::Borrowed(slice) = *children else { return None };
        let mut run = *reuse_run;
        let mut patch_undo = PendingUndoGuard::new();
        while *j < slice.len() {
            let idx = *j;
            let hint = *next_old_child;
            let child_ref = &slice[idx];
            let try_plain = match classify_plain_child(child_ref) {
                Some(Ok(bits)) => {
                    if let Some(reused) = try_reuse_plain_in_container_ref(
                        child_ref, idx, hint, bits, &ctx, &mut run, &mut patch_undo, t,
                    ) {
                        record_reused_inline(
                            *me, *kids_start, all_reused, child_mark, node_count, j,
                            next_old_child, expected_child, reused, t, plain_kids, child_slots,
                        );
                        continue;
                    }
                    false
                }
                Some(Err(())) => false,
                None => true,
            };
            run.flush(t.taffy);
            *reuse_run = ReuseRun::default();
            return Some((FlattenInput::Borrowed(child_ref), env.place(idx), try_plain, hint));
        }
        *reuse_run = run;
        None
    }

    #[doc(hidden)] pub fn finish(
        mut self,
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
            self.reuse_run.flush_with_root(self.old_taffy, t.taffy);
            debug_assert_eq!(
                self.matched.needs_touch,
                slot_needs_touch(t.tree.node(self.me).flags, self.matched.new_vm)
            );
            if self.matched.needs_touch {
                touch_reused_plain_slot(t.tree, self.me, self.matched.new_vm, t.undo, t.delta);
            }
            record_plain_reuse_hit();
            DoneNode { slot: self.old_taffy, dirty: false, count: self.node_count, reused: true, contents: false }
        } else {
            self.reuse_run.flush(t.taffy);
            t.tree.replace_children(self.me, new_children, t.undo, t.delta);
            let mark = self.child_mark.unwrap_or_else(|| {
                let m = t.taffy.begin_children();
                for s in plain_kids.drain(self.kids_start..) {
                    push_layout_slot(t.tree, t.taffy, s);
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
            DoneNode { slot, dirty, count: self.node_count, reused: false, contents: false }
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
