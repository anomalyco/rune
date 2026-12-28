//! Hoisted container context, contiguous identity-slot batching, and 1-level child matching for
//! same-slot plain reuse.

#![forbid(unsafe_code)]

use super::super::*;
use super::defer_patch::{self, ContentCheck, opt_bytes_eq};
use super::{
    MAX_PLAIN_REUSE_CHILDREN, is_plain_reuse_parent, plain_node_matches, record_plain_reuse_hit,
    split_plain_extra, touch_reused_plain_slot,
};

const TOUCH_FLAGS_MASK: u32 =
    types::NodeFlags::REBUILT | types::NodeFlags::REPAINTED | types::NodeFlags::VIRTUAL_MOUNT;

#[inline(always)]
pub(super) const fn slot_needs_touch(flags: types::NodeFlags, virtual_mount: bool) -> bool {
    let want = types::NodeFlags::REBUILT
        | if virtual_mount { types::NodeFlags::VIRTUAL_MOUNT } else { 0 };
    (flags.0 & TOUCH_FLAGS_MASK) != want
}

/// Buffers contiguous recycled identity slots `start..end` so `PlainContainerFrame` flushes
/// them via a single word-wise `LayoutStore::reuse_slot_range_identity` call.
#[derive(Clone, Copy, Default)]
pub(super) struct ReuseRun {
    start: u32,
    end: u32,
}

#[cold]
#[inline(never)]
fn flush_range_cold(start: u32, end: u32, taffy: &mut LayoutEngine) {
    taffy.reuse_slot_range_identity(start, end - start);
}

impl ReuseRun {
    #[inline(always)]
    pub(super) fn push_range(&mut self, start: u32, count: u32, taffy: &mut LayoutEngine) {
        if self.end == start {
            self.end = start + count;
        } else {
            if self.start != self.end {
                flush_range_cold(self.start, self.end, taffy);
            }
            self.start = start;
            self.end = start + count;
        }
    }

    #[inline(always)]
    pub(super) fn flush(&mut self, taffy: &mut LayoutEngine) {
        if self.start != self.end {
            flush_range_cold(self.start, self.end, taffy);
            self.start = 0;
            self.end = 0;
        }
    }

    #[inline]
    pub(super) fn flush_with_root(mut self, root: SlotId, taffy: &mut LayoutEngine) {
        if self.start != self.end && root.0.checked_add(1) == Some(self.start) {
            taffy.reuse_slot_range_identity(root.0, self.end - root.0);
        } else {
            self.flush(taffy);
            taffy.reuse_slot(root, root.0);
        }
    }
}

/// Loop-invariant parent and frame state hoisted once per `PlainContainerFrame`.
#[derive(Clone, Copy)]
pub(super) struct PlainChildCtx {
    pub(super) parent_idx: usize,
    pub(super) base_root_flags: types::NodeFlags,
    pub(super) base_child_flags: types::NodeFlags,
    pub(super) motion: Spring,
    pub(super) hw_idx: u8,
    pub(super) lang_idx: u8,
    pub(super) scale_bits: u32,
    pub(super) foreground: Option<Color>,
    pub(super) parent_in_whole_rows: bool,
    pub(super) allow_defer_patch: bool,
    pub(super) is_full_flattening: bool,
}

impl PlainChildCtx {
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn new(
        parent_idx: usize,
        parent_node: &Node,
        in_row: RowLayout,
        motion: Spring,
        scale_bits: u32,
        foreground: Option<Color>,
        allow_defer_patch: bool,
        is_full_flattening: bool,
    ) -> Option<Self> {
        if !is_plain_reuse_parent(parent_node) {
            return None;
        }
        let mut base_root_flags = types::NodeFlags::default();
        base_root_flags.set_in_row(in_row);
        base_root_flags.set(types::NodeFlags::INSTANT_CHANGES, parent_node.instant_changes());
        base_root_flags.set(types::NodeFlags::INSTANT_ENTRANCES, parent_node.instant_entrances());
        base_root_flags.set(types::NodeFlags::INERT, parent_node.inert());
        base_root_flags.set(types::NodeFlags::SELECTION_OFF, parent_node.selection_off());
        base_root_flags.set(types::NodeFlags::IN_FLOW, true);
        base_root_flags.set(types::NodeFlags::FREEZE_WHILE_SELECTED, parent_node.freeze_while_selected());
        let parent_in_whole_rows = parent_node.in_whole_rows();
        base_root_flags.set(types::NodeFlags::IN_WHOLE_ROWS, parent_in_whole_rows);
        let mut base_child_flags = base_root_flags;
        if in_row == RowLayout::Free && parent_node.growth.is_some() {
            base_child_flags.set_in_row(RowLayout::Snaps);
        }
        Some(Self {
            parent_idx,
            base_root_flags,
            base_child_flags,
            motion,
            hw_idx: parent_node.hover_within_idx,
            lang_idx: parent_node.lang_idx,
            scale_bits,
            foreground,
            parent_in_whole_rows,
            allow_defer_patch,
            is_full_flattening,
        })
    }

    #[inline]
    pub(super) fn read_allow_defer_patch() -> bool {
        defer_patch::is_allowed()
    }
}

#[derive(Clone, Copy)]
pub(super) struct PlainMatch {
    pub(super) root: types::NodeSlot,
    pub(super) new_vm: bool,
    pub(super) root_deferred: bool,
    pub(super) child_slots: [types::NodeSlot; MAX_PLAIN_REUSE_CHILDREN],
    pub(super) patch_mask: u8,
    pub(super) touch_mask: u8,
}

#[cold]
#[inline(never)]
fn touch_reused_plain_mask(
    tree: &mut types::TreeState,
    root_slot: types::NodeSlot,
    root_vm: bool,
    child_slots: &[types::NodeSlot],
    touch_mask: u8,
    undo: &mut types::CommitUndo,
    delta: &mut types::CommitDelta,
) {
    if (touch_mask & 1) != 0 {
        touch_reused_plain_slot(tree, root_slot, root_vm, undo, delta);
    }
    let mut rem = touch_mask >> 1;
    while rem != 0 {
        let k = rem.trailing_zeros() as usize;
        rem &= rem - 1;
        touch_reused_plain_slot(tree, child_slots[k], false, undo, delta);
    }
}

/// Validates a single direct leaf child's identity, inline motion, empty cold slot, and text
/// content equality in one pass over `old_child` and `NodeExtra`.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn precheck_plain_child<'a>(
    child: &El,
    old_child: &'a Node,
    cs: types::NodeSlot,
    oi: types::NodeSlot,
    root_taffy: SlotId,
    lang_idx: u8,
    allow_defer: &mut Option<bool>,
    tree: &types::TreeState,
    taffy: &LayoutEngine,
) -> Option<(u8, Option<&'a TextSpec>, ContentCheck)> {
    let cs_taffy = SlotId(cs as u32);
    let (cf, co) = child.cold.plain_instant_motion()?;
    let c_inline = types::NodeLayoutFlags::encode_instant_motion(cf, co);
    if !child.children.is_empty()
        || tree.first_present_child(cs).is_some()
        || old_child.parent() != Some(oi)
        || old_child.taffy != cs_taffy
        || old_child.layout_flags.inline_cold_bits() != c_inline
        || !opt_bytes_eq(old_child.key.as_deref().map(str::as_bytes), child.key.as_bytes())
        || !taffy.can_reuse(old_child.id.0, cs_taffy)
    {
        return None;
    }
    let old_tn = split_plain_extra(old_child)?;
    match (child.text.as_deref(), old_tn) {
        (None, None) => Some((c_inline, None, ContentCheck::KnownEqual)),
        (Some(nt), Some(tn)) => {
            let ot = &*tn.spec;
            if nt.is_input_plain_content() || ot.is_input_plain_content() {
                return None;
            }
            if nt.content_eq(ot) {
                Some((c_inline, Some(ot), ContentCheck::KnownEqual))
            } else {
                let allowed = *allow_defer.get_or_insert_with(defer_patch::is_allowed);
                debug_assert_eq!(allowed, defer_patch::is_allowed());
                if !defer_patch::can_patch_child(
                    child, old_child, tn.layout.is_some(), root_taffy, lang_idx, taffy, allowed,
                ) {
                    return None;
                }
                Some((c_inline, Some(ot), ContentCheck::KnownDifferDefer))
            }
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn match_plain_children(
    el: &El,
    oi: types::NodeSlot,
    new_vm: bool,
    root_in_whole_rows: bool,
    root_old_flags: types::NodeFlags,
    ctx: &PlainChildCtx,
    mut allow_defer: Option<bool>,
    tree: &types::TreeState,
    taffy: &LayoutEngine,
) -> Option<PlainMatch> {
    let child_len = el.children.len();
    let root_deferred = root_old_flags.has(types::NodeFlags::DEFERRED_OFFSCREEN);
    let mut touch_mask = u8::from(slot_needs_touch(root_old_flags, new_vm));
    let mut child_slots = [0usize; MAX_PLAIN_REUSE_CHILDREN];
    if child_len == 0 {
        if tree.first_present_child(oi).is_some() {
            return None;
        }
        return Some(PlainMatch { root: oi, new_vm, root_deferred, child_slots, patch_mask: 0, touch_mask });
    }
    let root_taffy = SlotId(oi as u32);
    let mut base_child_flags = ctx.base_child_flags;
    if root_in_whole_rows {
        base_child_flags.set(types::NodeFlags::IN_WHOLE_ROWS, true);
    }
    if child_len == 1 {
        let c0 = tree.first_present_child(oi)?;
        if node_prep::next_present_sibling(tree, c0).is_some() {
            return None;
        }
        let child = &el.children[0];
        let old_child = tree.node(c0);
        let (c_inline, old_text, content) = precheck_plain_child(
            child, old_child, c0, oi, root_taffy, ctx.lang_idx, &mut allow_defer, tree, taffy,
        )?;
        let mut child_flags = base_child_flags;
        if child.style.whole_rows_column() {
            child_flags.set(types::NodeFlags::IN_WHOLE_ROWS, true);
        }
        if !plain_node_matches::<false, false, false>(
            child, old_child, old_text, c_inline, content, child_flags,
            ctx.motion, ctx.hw_idx, ctx.lang_idx, ctx.scale_bits, ctx.foreground, taffy, &tree.tables,
        ) {
            return None;
        }
        debug_assert_eq!(old_child.path.as_str(), node_path(tree.node(oi).path.as_str(), child.key.as_deref(), 0).as_str());
        child_slots[0] = c0;
        let patch_mask = u8::from(content == ContentCheck::KnownDifferDefer);
        touch_mask |= u8::from(slot_needs_touch(old_child.flags, false)) << 1;
        return Some(PlainMatch { root: oi, new_vm, root_deferred, child_slots, patch_mask, touch_mask });
    }
    match_plain_multi_children(
        el, oi, new_vm, root_deferred, root_taffy, base_child_flags, touch_mask,
        ctx, allow_defer, tree, taffy,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn match_plain_multi_children(
    el: &El,
    oi: types::NodeSlot,
    new_vm: bool,
    root_deferred: bool,
    root_taffy: SlotId,
    base_child_flags: types::NodeFlags,
    mut touch_mask: u8,
    ctx: &PlainChildCtx,
    mut allow_defer: Option<bool>,
    tree: &types::TreeState,
    taffy: &LayoutEngine,
) -> Option<PlainMatch> {
    let child_len = el.children.len();
    let mut child_slots = [0usize; MAX_PLAIN_REUSE_CHILDREN];
    let mut found_children = 0usize;
    for c in tree.children(oi) {
        if !tree.is_present(c) {
            continue;
        }
        if found_children >= child_len {
            return None;
        }
        child_slots[found_children] = c;
        found_children += 1;
    }
    if found_children != child_len {
        return None;
    }
    // Two-pass check for 2..=4 children so 1-dirty-leaf rows bail before comparing earlier styles,
    // while forwarding loaded `Node` / `TextSpec` pointers so Pass 2 avoids re-chasing `NodeExtra`.
    let mut patch_mask: u8 = 0;
    let mut pre: [Option<(&Node, Option<&TextSpec>, u8, ContentCheck)>; MAX_PLAIN_REUSE_CHILDREN] =
        [None; MAX_PLAIN_REUSE_CHILDREN];
    for (k, child) in el.children.iter().enumerate() {
        let cs = child_slots[k];
        let old_child = tree.node(cs);
        let (c_inline, old_text, content) = precheck_plain_child(
            child, old_child, cs, oi, root_taffy, ctx.lang_idx, &mut allow_defer, tree, taffy,
        )?;
        if content == ContentCheck::KnownDifferDefer {
            patch_mask |= 1u8 << k;
        }
        pre[k] = Some((old_child, old_text, c_inline, content));
    }
    for (k, child) in el.children.iter().enumerate() {
        let Some((old_child, old_text, c_inline, content)) = pre[k] else { return None };
        let mut child_flags = base_child_flags;
        if child.style.whole_rows_column() {
            child_flags.set(types::NodeFlags::IN_WHOLE_ROWS, true);
        }
        if !plain_node_matches::<false, false, false>(
            child, old_child, old_text, c_inline, content, child_flags,
            ctx.motion, ctx.hw_idx, ctx.lang_idx, ctx.scale_bits, ctx.foreground, taffy, &tree.tables,
        ) {
            return None;
        }
        debug_assert_eq!(old_child.path.as_str(), node_path(tree.node(oi).path.as_str(), child.key.as_deref(), k).as_str());
        touch_mask |= u8::from(slot_needs_touch(old_child.flags, false)) << (k + 1);
    }
    Some(PlainMatch { root: oi, new_vm, root_deferred, child_slots, patch_mask, touch_mask })
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn commit_plain_match(
    m: &PlainMatch,
    child_len: usize,
    ctx: &PlainChildCtx,
    reuse_run: Option<&mut ReuseRun>,
    patch_undo: Option<&mut defer_patch::PendingUndoGuard>,
    t: &mut FlattenTarget<'_, '_>,
    take_spec: impl FnMut(usize) -> Option<crate::cold::SharedBox<TextSpec>>,
) -> source::DoneNode {
    let kids = &m.child_slots[..child_len];
    let r = m.root as u32;
    let root_taffy = SlotId(r);
    if let Some(run) = reuse_run {
        match kids {
            [] => run.push_range(r, 1, t.taffy),
            &[c0] if c0 as u32 == r + 1 => run.push_range(r, 2, t.taffy),
            &[c0, c1] if c0 as u32 == r + 1 && c1 as u32 == r + 2 => run.push_range(r, 3, t.taffy),
            _ => {
                run.push_range(r, 1, t.taffy);
                for &c in kids {
                    run.push_range(c as u32, 1, t.taffy);
                }
            }
        }
        if m.patch_mask != 0 && !ctx.is_full_flattening {
            run.flush(t.taffy);
        }
    } else if kids.is_empty() {
        t.taffy.reuse_slot(root_taffy, r);
    } else if kids.iter().enumerate().all(|(k, &c)| c as u32 == r + 1 + k as u32) {
        t.taffy.reuse_slot_range_identity(r, 1 + child_len as u32);
    } else {
        let mut batch = [SlotId(0); MAX_PLAIN_REUSE_CHILDREN + 1];
        batch[0] = root_taffy;
        for (k, &c) in kids.iter().enumerate() {
            batch[k + 1] = SlotId(c as u32);
        }
        t.taffy.reuse_slots_identity(batch[..1 + child_len].iter().copied());
    }
    if m.touch_mask != 0 {
        touch_reused_plain_mask(t.tree, m.root, m.new_vm, kids, m.touch_mask, t.undo, t.delta);
    }
    record_plain_reuse_hit();
    if m.patch_mask != 0 {
        let mut local_undo = defer_patch::PendingUndoGuard::new();
        let undo_guard = patch_undo.unwrap_or(&mut local_undo);
        defer_patch::apply_patch_mask(
            t.tree, t.taffy, m.root, m.root_deferred, kids, m.patch_mask,
            ctx.scale_bits, ctx.foreground, undo_guard, take_spec,
        );
    }
    source::DoneNode { slot: root_taffy, dirty: false, count: 1 + child_len, reused: true, contents: false }
}
