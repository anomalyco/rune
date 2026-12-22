//! Linear warm-remount splicing of [`ParkedFlatSubtree`] records back into sparse `TreeState`
//! slots (`NodeSlot == SlotId`), `tables`, `path_ids`, and `LayoutEngine` with preserved `NodeId`s
//! and warm `CompactCache` / `box_rect` restoration.

#![forbid(unsafe_code)]

use super::*;

#[inline]
fn pixel_aspects_match(core: &ParkedFlatCore) -> bool {
    !core.has_pixel_aspect
        || core.nodes.iter().all(|pnode| {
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
/// verification. Returns `None` if any slot is no longer parked or is already alive in `tree`.
fn validate_parked_ids(
    parked: &ParkedFlatSubtree,
    taffy: &LayoutEngine,
    tree: &types::TreeState,
) -> Option<bool> {
    let core = &parked.core;
    if core.nodes.is_empty() || core.nodes.len() != parked.slots.len() {
        return None;
    }
    let fast_ids = parked.path_ids_resident
        && core.nodes[0].id != NodeId(0)
        && tree.path_ids.get(core.nodes[0].path.as_str()).copied() == Some(core.nodes[0].id);
    let slot_free_or_same_exit = |slot: SlotId, id: NodeId| {
        let s = slot.0 as usize;
        !tree.is_alive(s) || (tree.is_exiting(s) && tree.node(s).id == id)
    };
    if fast_ids {
        for (pnode, &slot) in core.nodes.iter().zip(parked.slots.iter()) {
            if pnode.id == NodeId(0)
                || !taffy.is_slot_parked(pnode.id.0, slot)
                || !slot_free_or_same_exit(slot, pnode.id)
            {
                return None;
            }
        }
        Some(true)
    } else {
        for (pnode, &slot) in core.nodes.iter().zip(parked.slots.iter()) {
            if pnode.id == NodeId(0)
                || !taffy.is_slot_parked(pnode.id.0, slot)
                || !slot_free_or_same_exit(slot, pnode.id)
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
    let mut max_slot = 0usize;
    for &slot in parked.slots.iter() {
        max_slot = max_slot.max(slot.0 as usize);
    }
    tree.ensure_slot_len(max_slot + 1);
    delta.unparked.reserve(parked.slots.len());

    let (mut mi, mut hi, mut li) = (0usize, 0usize, 0usize);
    for (k, (pnode, &slot)) in core.nodes.iter().zip(parked.slots.iter()).enumerate() {
        let path = if fast_ids {
            debug_assert_eq!(
                tree.path_ids.get(pnode.path.as_str()).copied(),
                Some(pnode.id),
                "fast parked splice requires resident path_ids mapping"
            );
            pnode.path.clone()
        } else {
            match tree.path_ids.get_key_value(pnode.path.as_str()) {
                Some((existing, &id)) => {
                    debug_assert_eq!(id, pnode.id);
                    existing.clone()
                }
                None => {
                    tree.path_ids.insert(pnode.path.clone(), pnode.id);
                    pnode.path.clone()
                }
            }
        };
        let s = slot.0 as usize;
        let mut n = pnode.clone();
        n.id = pnode.id;
        n.path = path;
        n.taffy = slot;
        let keep_epoch = fast_ids
            && pnode.epoch != 0
            && n.input.is_none()
            && !n.is_secure()
            && !n.has_table_overflow()
            && n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref()).is_none();
        if !keep_epoch {
            n.epoch = crate::runtime::paint::state::next_epoch();
        }
        n.flags.set(types::NodeFlags::REBUILT, true);
        n.flags.set(types::NodeFlags::REPAINTED, true);
        n.set_virtual_mount(pnode.parent().is_none() && root_vm);

        let ku = k as u32;
        while let Some(&(mk, spring)) = core.motions.get(mi) {
            if mk == ku {
                tree.tables.set_node_motion(&mut n, spring);
                mi += 1;
            } else {
                break;
            }
        }
        while let Some(&(hk, hw)) = core.hover_withins.get(hi) {
            if hk == ku {
                tree.tables.set_node_hover_within(&mut n, Some(hw));
                hi += 1;
            } else {
                break;
            }
        }
        while let Some(&(lk, lang)) = core.langs.get(li) {
            if lk == ku {
                tree.tables.set_node_lang(&mut n, Some(lang));
                li += 1;
            } else {
                break;
            }
        }

        let new_parent = match pnode.parent() {
            None => parent,
            Some(rp) => Some(parked.slots[rp].0 as usize),
        };
        if tree.is_exiting(s) {
            tree.revive_exiting_slot(s, undo);
            tree.detach_slot(s, undo, delta);
            n.set_parent(new_parent);
            tree.update_slot(s, n, undo, delta);
        } else {
            tree.insert_slot(s, n, new_parent, undo, delta);
        }
        if pnode.parent().is_some()
            && let Some(p) = new_parent
        {
            tree.attach_child_tail(p, s, undo, delta);
        }
        delta.unparked.push(s);
    }
    debug_assert_eq!(mi, core.motions.len());
    debug_assert_eq!(hi, core.hover_withins.len());
    debug_assert_eq!(li, core.langs.len());

    taffy.unpark_slots_identity(&parked.slots);
    ctx.reused_count += core.nodes.len();

    let mut outer_sibling_roots = rune_core::SmallVec::new();
    if matches!(core.key, ParkedKey::Sibling(_)) {
        for (k, pnode) in core.nodes.iter().enumerate() {
            if pnode.parent().is_none() {
                outer_sibling_roots.push(parked.slots[k].0 as types::NodeSlot);
            }
        }
    }
    ctx.pending.push(PendingFlat {
        target: core.key.flat_target(),
        root_slot: parked.slots[0].0 as types::NodeSlot,
        sibling_roots: outer_sibling_roots,
        node_count: core.nodes.len(),
        inherited: core.inherited,
        hover_within: core.hover_within,
    });
    for nf in &core.nested_flats {
        let start = nf.offset as usize;
        let len = nf.len as usize;
        let Some(end) = start.checked_add(len) else {
            continue;
        };
        if len == 0 || end > parked.slots.len() {
            continue;
        }
        let mut sibling_roots = rune_core::SmallVec::new();
        if matches!(nf.target, FlatTarget::Sibling(_)) {
            let sib_parent = core.nodes[start].parent();
            for k in start..end {
                if core.nodes[k].parent() == sib_parent {
                    sibling_roots.push(parked.slots[k].0 as types::NodeSlot);
                }
            }
            if sibling_roots.is_empty() {
                continue;
            }
        }
        ctx.pending.push(PendingFlat {
            target: nf.target,
            root_slot: parked.slots[start].0 as types::NodeSlot,
            sibling_roots,
            node_count: len,
            inherited: nf.inherited,
            hover_within: nf.hover_within,
        });
    }
    parked.slots[0]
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
    if (has_virtual && core.virtuals.is_empty())
        || core.inherited != inherited
        || core.hover_within != hover_within
        || core.text_epoch != text_epoch
        || core.scale_bits != inherited.scale_bits
        || el.key.as_deref() != core.nodes[0].key.as_deref()
        || !super::super::path_matches(
            core.nodes[0].path.as_str(),
            parent_path,
            el.key.as_deref(),
            index,
        )
        || !pixel_aspects_match(core)
    {
        return None;
    }
    let fast_ids = validate_parked_ids(parked, taffy, tree)?;
    if sx_expect.is_some_and(|exp| !exp.matches(taffy.style(parked.slots[0]))) {
        return None;
    }
    let root_vm = el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
    let root_slot =
        splice_parked_nodes(parked, fast_ids, parent, root_vm, taffy, tree, delta, undo, ctx);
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
    if core.virtuals.is_empty()
        || core.inherited != inherited
        || core.hover_within != hover_within
        || core.text_epoch != text_epoch
        || core.scale_bits != inherited.scale_bits
        || el.key.as_deref() != core.nodes[0].key.as_deref()
        || !super::super::path_matches(
            core.nodes[0].path.as_str(),
            parent_path,
            el.key.as_deref(),
            index,
        )
        || !pixel_aspects_match(core)
    {
        return None;
    }
    let fast_ids = validate_parked_ids(parked, taffy, tree)?;
    if sx_expect.is_some_and(|exp| !exp.matches(taffy.style(parked.slots[0]))) {
        return None;
    }
    let root_vm = el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
    let root_slot =
        splice_parked_nodes(parked, fast_ids, parent, root_vm, taffy, tree, delta, undo, ctx);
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
        || !pixel_aspects_match(core)
    {
        return false;
    }
    let Some(fast_ids) = validate_parked_ids(parked, taffy, tree) else {
        return false;
    };
    let mut found_roots = 0usize;
    for pnode in core.nodes.iter() {
        if pnode.parent().is_none() {
            let Some(child_el) = children_slice.get(found_roots) else {
                return false;
            };
            if child_el.key.as_deref() != pnode.key.as_deref()
                || !super::super::path_matches(
                    pnode.path.as_str(),
                    parent_path,
                    child_el.key.as_deref(),
                    first_child_idx + found_roots,
                )
            {
                return false;
            }
            found_roots += 1;
        }
    }
    if found_roots != children_slice.len() {
        return false;
    }
    let _ = splice_parked_nodes(
        parked,
        fast_ids,
        Some(parent),
        false,
        taffy,
        tree,
        delta,
        undo,
        ctx,
    );
    let mut root_idx = 0usize;
    for (k, pnode) in core.nodes.iter().enumerate() {
        if pnode.parent().is_none() {
            let slot = parked.slots[k];
            let node = tree.node_mut(slot.0 as usize);
            node.set_virtual_mount(
                children_slice[root_idx]
                    .flags
                    .has(crate::el::ElFlags::VIRTUAL_MOUNT),
            );
            taffy.push_child(slot);
            root_idx += 1;
        }
    }
    deck.note_spliced(core.key);
    #[cfg(any(test, feature = "test-helpers"))]
    deck.splices.set(deck.splices.get() + 1);
    true
}
