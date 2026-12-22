//! Zero-copy warm-remount splicing of [`ParkedFlatSubtree`] records back into sparse `TreeState`
//! slots (`NodeSlot == SlotId`), `path_ids`, and `LayoutEngine` with preserved `NodeId`s and warm
//! `CompactCache` / `box_rect` restoration.

#![forbid(unsafe_code)]

use super::*;

#[inline]
fn pixel_aspects_match(core: &ParkedHeader, slots: &[SlotId], tree: &types::TreeState) -> bool {
    !core.has_pixel_aspect
        || slots.iter().all(|&slot| {
            let pnode = tree.parked_node(slot.0 as usize);
            pnode.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| {
                pnode
                    .vis
                    .pixels
                    .as_ref()
                    .is_some_and(|p| super::super::super::flatten::pixel_ratio(p) == r)
            })
        })
}

/// Checks whether `parked` can take the zero-probe fast path (all parked `(path, id)` pairs are
/// still resident in `tree.path_ids` and unused this commit) or falls back to per-node `path_ids`
/// verification, populating `slot_buf` in DFS pre-order. Returns `None` if any slot is no longer
/// parked or is already alive as a non-matching node in `tree`.
fn validate_parked_ids(
    parked: &ParkedFlatSubtree,
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    slot_buf: &mut Vec<SlotId>,
) -> Option<bool> {
    let core = &parked.core;
    let expected = core.node_count as usize;
    if expected == 0
        || parked.roots.is_empty()
        || parked.roots.len() != core.root_count as usize
        || !tree.collect_parked_slots(&parked.roots, expected, slot_buf)
        || slot_buf.len() != expected
    {
        return None;
    }
    let root0 = tree.parked_node(slot_buf[0].0 as usize);
    let fast_ids = parked.path_ids_resident
        && root0.id != NodeId(0)
        && tree.path_ids.get(root0.path.as_str()).copied() == Some(root0.id);
    let slot_free_or_same_exit = |s: usize, id: NodeId| {
        !tree.is_alive(s) || (tree.is_exiting(s) && tree.node(s).id == id)
    };
    if fast_ids {
        for &slot in slot_buf.iter() {
            let s = slot.0 as usize;
            if !tree.is_parked(s) {
                return None;
            }
            let pnode = tree.parked_node(s);
            if pnode.id == NodeId(0)
                || !taffy.is_slot_parked(pnode.id.0, slot)
                || !slot_free_or_same_exit(s, pnode.id)
            {
                return None;
            }
        }
        Some(true)
    } else {
        for &slot in slot_buf.iter() {
            let s = slot.0 as usize;
            if !tree.is_parked(s) {
                return None;
            }
            let pnode = tree.parked_node(s);
            if pnode.id == NodeId(0)
                || !taffy.is_slot_parked(pnode.id.0, slot)
                || !slot_free_or_same_exit(s, pnode.id)
            {
                return None;
            }
            match tree.path_ids.get(pnode.path.as_str()).copied() {
                Some(id) if id == pnode.id => {}
                Some(_) => return None,
                None if tree.node_index.contains_key(&pnode.id) => return None,
                None => {}
            }
        }
        Some(false)
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn splice_parked_nodes(
    parked: &ParkedFlatSubtree,
    slots: &[SlotId],
    fast_ids: bool,
    parent: Option<types::NodeSlot>,
    root_vm: bool,
    taffy: &mut LayoutEngine,
    tree: &mut types::TreeState,
    delta: &mut types::CommitDelta,
    undo: &mut types::CommitUndo,
    ctx: &mut MemoFlattenCtx<'_>,
) -> SlotId {
    let core = &parked.core;
    let node_count = core.node_count as usize;
    debug_assert_eq!(slots.len(), node_count);

    tree.unpark_slots(parked.roots.as_slice(), slots, fast_ids, parent, root_vm, undo, delta);
    taffy.unpark_slots_identity(slots);
    ctx.reused_count += node_count;

    let mut outer_sibling_roots = rune_core::SmallVec::new();
    if matches!(core.key, ParkedKey::Sibling(_)) {
        for &r in parked.roots.iter() {
            outer_sibling_roots.push(r.0 as types::NodeSlot);
        }
    }
    ctx.pending.push(PendingFlat {
        target: core.key.flat_target(),
        root_slot: parked.roots[0].0 as types::NodeSlot,
        sibling_roots: outer_sibling_roots,
        node_count,
        inherited: core.inherited,
        hover_within: core.hover_within,
    });
    for nf in &core.nested_flats {
        let start = nf.offset as usize;
        let len = nf.len as usize;
        let Some(end) = start.checked_add(len) else {
            continue;
        };
        if len == 0 || end > slots.len() {
            continue;
        }
        let mut sibling_roots = rune_core::SmallVec::new();
        if matches!(nf.target, FlatTarget::Sibling(_)) {
            let sib_parent = tree.node(slots[start].0 as usize).parent();
            for &sl in &slots[start..end] {
                if tree.node(sl.0 as usize).parent() == sib_parent {
                    sibling_roots.push(sl.0 as types::NodeSlot);
                }
            }
            if sibling_roots.is_empty() {
                continue;
            }
        }
        ctx.pending.push(PendingFlat {
            target: nf.target,
            root_slot: slots[start].0 as types::NodeSlot,
            sibling_roots,
            node_count: len,
            inherited: nf.inherited,
            hover_within: nf.hover_within,
        });
    }
    parked.roots[0]
}

/// Attempts a warm remount splice for a `Built` memo from [`ParkedSubtrees`] when it was not in
/// the outgoing commit's live `flattened` map.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_splice_parked_memo(
    built: &crate::memo::Built,
    el: &El,
    parent: Option<types::NodeSlot>,
    parent_path: &str,
    index: usize,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    sx_expect: Option<ScrollXRootExpect>,
    taffy: &mut LayoutEngine,
    tree: &mut types::TreeState,
    delta: &mut types::CommitDelta,
    undo: &mut types::CommitUndo,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let (deck, text_epoch) = ctx.parked?;
    let has_virtual = el.flags.has(crate::el::ElFlags::HAS_VIRTUAL) || built.children.has_virtual;
    if parent.is_none()
        || !ctx.committing
        || ctx.scope_parent.is_some()
        || built.has_retained
        || built.has_portal
        || built.has_overlay_target
        || built.has_surface
        || ctx.frozen_texts.is_some_and(|m| !m.is_empty())
    {
        return None;
    }
    let parked = deck.get(ParkedKey::Memo(built.id))?;
    let core = &parked.core;
    let &first_root = parked.roots.first()?;
    if (has_virtual && core.virtuals.is_empty())
        || core.inherited != inherited
        || core.hover_within != hover_within
        || core.text_epoch != text_epoch
        || core.scale_bits != inherited.scale_bits
        || !tree.is_parked(first_root.0 as usize)
    {
        return None;
    }
    let root_node = tree.parked_node(first_root.0 as usize);
    if el.key.as_deref() != root_node.key.as_deref()
        || !super::super::path_matches(
            root_node.path.as_str(),
            parent_path,
            el.key.as_deref(),
            index,
        )
    {
        return None;
    }
    let mut slot_buf = deck.slot_buf.borrow_mut();
    let fast_ids = validate_parked_ids(parked, taffy, tree, &mut slot_buf)?;
    if !pixel_aspects_match(core, &slot_buf, tree)
        || sx_expect.is_some_and(|exp| !exp.matches(taffy.style(first_root)))
    {
        return None;
    }
    let root_vm = el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
    let root_slot = splice_parked_nodes(
        parked, &slot_buf, fast_ids, parent, root_vm, taffy, tree, delta, undo, ctx,
    );
    deck.note_spliced(core.key);
    #[cfg(any(test, feature = "test-helpers"))]
    deck.splices.set(deck.splices.get() + 1);
    Some(root_slot)
}

/// Attempts a warm remount splice for a `virtual_rows` list (`FlatTarget::List`) from
/// [`ParkedSubtrees`] when `keeps_parked_list_window` already verified its mounted window.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_splice_parked_list(
    el: &El,
    list_id: u64,
    parent: Option<types::NodeSlot>,
    parent_path: &str,
    index: usize,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    sx_expect: Option<ScrollXRootExpect>,
    taffy: &mut LayoutEngine,
    tree: &mut types::TreeState,
    delta: &mut types::CommitDelta,
    undo: &mut types::CommitUndo,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let (deck, text_epoch) = ctx.parked?;
    if parent.is_none()
        || !ctx.committing
        || ctx.scope_parent.is_some()
        || ctx.frozen_texts.is_some_and(|m| !m.is_empty())
    {
        return None;
    }
    let parked = deck.get(ParkedKey::List(list_id))?;
    let core = &parked.core;
    let &first_root = parked.roots.first()?;
    if core.virtuals.is_empty()
        || core.inherited != inherited
        || core.hover_within != hover_within
        || core.text_epoch != text_epoch
        || core.scale_bits != inherited.scale_bits
        || !tree.is_parked(first_root.0 as usize)
    {
        return None;
    }
    let root_node = tree.parked_node(first_root.0 as usize);
    if el.key.as_deref() != root_node.key.as_deref()
        || !super::super::path_matches(
            root_node.path.as_str(),
            parent_path,
            el.key.as_deref(),
            index,
        )
    {
        return None;
    }
    let mut slot_buf = deck.slot_buf.borrow_mut();
    let fast_ids = validate_parked_ids(parked, taffy, tree, &mut slot_buf)?;
    if !pixel_aspects_match(core, &slot_buf, tree)
        || sx_expect.is_some_and(|exp| !exp.matches(taffy.style(first_root)))
    {
        return None;
    }
    let root_vm = el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
    let root_slot = splice_parked_nodes(
        parked, &slot_buf, fast_ids, parent, root_vm, taffy, tree, delta, undo, ctx,
    );
    deck.note_spliced(core.key);
    #[cfg(any(test, feature = "test-helpers"))]
    deck.splices.set(deck.splices.get() + 1);
    Some(root_slot)
}

/// Attempts a warm remount splice for a retained-sibling range from [`ParkedSubtrees`], pushing
/// each direct root onto `taffy`'s active child list.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_splice_parked_sibling_range(
    key: SiblingSpanKey,
    children_slice: &[El],
    first_child_idx: usize,
    parent: types::NodeSlot,
    parent_path: &str,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    taffy: &mut LayoutEngine,
    tree: &mut types::TreeState,
    delta: &mut types::CommitDelta,
    undo: &mut types::CommitUndo,
    ctx: &mut MemoFlattenCtx<'_>,
) -> bool {
    let Some((deck, text_epoch)) = ctx.parked else {
        return false;
    };
    if !ctx.committing
        || ctx.scope_parent.is_some()
        || children_slice.is_empty()
        || ctx.frozen_texts.is_some_and(|m| !m.is_empty())
    {
        return false;
    }
    let Some(parked) = deck.get(ParkedKey::Sibling(key)) else {
        return false;
    };
    let core = &parked.core;
    if core.inherited != inherited
        || core.hover_within != hover_within
        || core.text_epoch != text_epoch
        || core.scale_bits != inherited.scale_bits
        || parked.roots.len() != children_slice.len()
    {
        return false;
    }
    for (ri, &r) in parked.roots.iter().enumerate() {
        let rs = r.0 as usize;
        if !tree.is_parked(rs) {
            return false;
        }
        let pnode = tree.parked_node(rs);
        let child_el = &children_slice[ri];
        if child_el.key.as_deref() != pnode.key.as_deref()
            || !super::super::path_matches(
                pnode.path.as_str(),
                parent_path,
                child_el.key.as_deref(),
                first_child_idx + ri,
            )
        {
            return false;
        }
    }
    let mut slot_buf = deck.slot_buf.borrow_mut();
    let Some(fast_ids) = validate_parked_ids(parked, taffy, tree, &mut slot_buf) else {
        return false;
    };
    if !pixel_aspects_match(core, &slot_buf, tree) {
        return false;
    }
    let _ = splice_parked_nodes(
        parked,
        &slot_buf,
        fast_ids,
        Some(parent),
        false,
        taffy,
        tree,
        delta,
        undo,
        ctx,
    );
    for (root_idx, &slot) in parked.roots.iter().enumerate() {
        let node = tree.node_mut(slot.0 as usize);
        node.set_virtual_mount(
            children_slice[root_idx]
                .flags
                .has(crate::el::ElFlags::VIRTUAL_MOUNT),
        );
        taffy.push_child(slot);
    }
    deck.note_spliced(core.key);
    #[cfg(any(test, feature = "test-helpers"))]
    deck.splices.set(deck.splices.get() + 1);
    true
}
