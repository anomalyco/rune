//! Linear warm-remount splicing of [`ParkedFlatSubtree`] records back into `nodes`, `tables`,
//! `path_ids`, and `LayoutEngine` with preserved `NodeId`s and warm `CompactCache` / `box_rect`
//! restoration.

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
/// still resident in `ctx.path_ids` and unused this commit) or falls back to per-node `path_ids`
/// verification. Returns `None` if any node's `NodeId` is already claimed earlier in this commit.
fn validate_parked_ids(
    parked: &ParkedFlatSubtree,
    taffy: &LayoutEngine,
    ctx: &MemoFlattenCtx<'_>,
) -> Option<bool> {
    let core = &parked.core;
    if core.nodes.is_empty() || core.nodes.len() != parked.slots.len() {
        return None;
    }
    let fast_ids = parked.path_ids_resident
        && core.nodes[0].id != NodeId(0)
        && ctx.path_ids.get(core.nodes[0].path.as_str()).copied() == Some(core.nodes[0].id);
    if fast_ids {
        for (pnode, &slot) in core.nodes.iter().zip(parked.slots.iter()) {
            if pnode.id == NodeId(0) || !taffy.is_slot_parked(pnode.id.0, slot) {
                return None;
            }
        }
        Some(true)
    } else {
        for (pnode, &slot) in core.nodes.iter().zip(parked.slots.iter()) {
            if pnode.id == NodeId(0) || !taffy.is_slot_parked(pnode.id.0, slot) {
                return None;
            }
            match ctx.path_ids.get(pnode.path.as_str()).copied() {
                Some(id) if id == pnode.id => {}
                Some(_) => return None,
                None if ctx.old_node_index.contains_key(&pnode.id) => return None,
                None => {}
            }
        }
        Some(false)
    }
}

#[allow(clippy::too_many_arguments)]
fn splice_parked_nodes(
    parked: &ParkedFlatSubtree,
    fast_ids: bool,
    parent: Option<usize>,
    root_vm: impl Fn(usize) -> bool,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> usize {
    let core = &parked.core;
    let len = core.nodes.len();
    let new_start = nodes.len();
    crate::runtime::types::reserve_quarter_octave(nodes, len);

    let mut root_idx = 0usize;
    for (pnode, &slot) in core.nodes.iter().zip(parked.slots.iter()) {
        let path = if fast_ids {
            debug_assert_eq!(
                ctx.path_ids.get(pnode.path.as_str()).copied(),
                Some(pnode.id),
                "fast parked splice requires resident path_ids mapping"
            );
            pnode.path.clone()
        } else {
            match ctx.path_ids.get_key_value(pnode.path.as_str()) {
                Some((existing, &id)) => {
                    debug_assert_eq!(id, pnode.id);
                    existing.clone()
                }
                None => {
                    ctx.path_ids.insert(pnode.path.clone(), pnode.id);
                    pnode.path.clone()
                }
            }
        };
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
        match pnode.parent() {
            None => {
                n.set_parent(parent);
                n.set_virtual_mount(root_vm(root_idx));
                root_idx += 1;
            }
            Some(rp) => {
                n.set_parent(Some(new_start + rp));
                n.set_virtual_mount(false);
            }
        }
        nodes.push(n);
    }

    for &(k, spring) in &core.motions {
        ctx.tables
            .set_node_motion(&mut nodes[new_start + k as usize], spring);
    }
    for &(k, hw) in &core.hover_withins {
        ctx.tables
            .set_node_hover_within(&mut nodes[new_start + k as usize], Some(hw));
    }
    for &(k, lang) in &core.langs {
        ctx.tables.set_node_lang(&mut nodes[new_start + k as usize], Some(lang));
    }

    taffy.unpark_slots(&parked.slots, new_start as u32);

    ctx.pending.push(PendingFlat {
        target: core.key.flat_target(),
        start: new_start,
        len,
        inherited: core.inherited,
        hover_within: core.hover_within,
    });
    for nf in &core.nested_flats {
        ctx.pending.push(PendingFlat {
            target: nf.target,
            start: new_start + nf.offset as usize,
            len: nf.len as usize,
            inherited: nf.inherited,
            hover_within: nf.hover_within,
        });
    }
    new_start
}

/// Attempts a warm remount splice for a `Built` memo from [`ParkedSubtrees`] when it was not in
/// the outgoing commit's live `flattened` map.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_splice_parked_memo(
    built: &crate::memo::Built,
    el: &El,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    sx_expect: Option<ScrollXRootExpect>,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let (deck, text_epoch) = ctx.parked?;
    let has_virtual = el.flags.has(crate::el::ElFlags::HAS_VIRTUAL) || built.children.has_virtual;
    if parent.is_none()
        || !ctx.committing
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
    let fast_ids = validate_parked_ids(parked, taffy, ctx)?;
    if sx_expect.is_some_and(|exp| !exp.matches(taffy.style(parked.slots[0]))) {
        return None;
    }
    let root_vm = el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
    let new_start = splice_parked_nodes(
        parked,
        fast_ids,
        parent,
        |_| root_vm,
        taffy,
        nodes,
        ctx,
    );
    deck.note_spliced(core.key);
    #[cfg(any(test, feature = "test-helpers"))]
    deck.splices.set(deck.splices.get() + 1);
    Some(nodes[new_start].taffy)
}

/// Attempts a warm remount splice for a `virtual_rows` list (`FlatTarget::List`) from
/// [`ParkedSubtrees`] when `keeps_parked_list_window` already verified its mounted window.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_splice_parked_list(
    el: &El,
    list_id: u64,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    sx_expect: Option<ScrollXRootExpect>,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let (deck, text_epoch) = ctx.parked?;
    if parent.is_none() || !ctx.committing || ctx.frozen_texts.is_some_and(|m| !m.is_empty()) {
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
    let fast_ids = validate_parked_ids(parked, taffy, ctx)?;
    if sx_expect.is_some_and(|exp| !exp.matches(taffy.style(parked.slots[0]))) {
        return None;
    }
    let root_vm = el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
    let new_start = splice_parked_nodes(
        parked,
        fast_ids,
        parent,
        |_| root_vm,
        taffy,
        nodes,
        ctx,
    );
    deck.note_spliced(core.key);
    #[cfg(any(test, feature = "test-helpers"))]
    deck.splices.set(deck.splices.get() + 1);
    Some(nodes[new_start].taffy)
}

/// Attempts a warm remount splice for a retained-sibling range from [`ParkedSubtrees`].
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_splice_parked_sibling_range(
    key: SiblingSpanKey,
    children_slice: &[El],
    first_child_idx: usize,
    parent: usize,
    parent_path: &str,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> bool {
    let Some((deck, text_epoch)) = ctx.parked else {
        return false;
    };
    if !ctx.committing || children_slice.is_empty() || ctx.frozen_texts.is_some_and(|m| !m.is_empty()) {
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
    let Some(fast_ids) = validate_parked_ids(parked, taffy, ctx) else {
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
    let new_start = splice_parked_nodes(
        parked,
        fast_ids,
        Some(parent),
        |r| {
            children_slice[r]
                .flags
                .has(crate::el::ElFlags::VIRTUAL_MOUNT)
        },
        taffy,
        nodes,
        ctx,
    );
    for (k, pnode) in core.nodes.iter().enumerate() {
        if pnode.parent().is_none() {
            taffy.push_child(nodes[new_start + k].taffy);
        }
    }
    deck.note_spliced(core.key);
    #[cfg(any(test, feature = "test-helpers"))]
    deck.splices.set(deck.splices.get() + 1);
    true
}