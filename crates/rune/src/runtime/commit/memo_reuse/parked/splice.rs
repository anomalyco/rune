//! Linear warm-remount splicing of [`ParkedFlatSubtree`] records back into `nodes`, `tables`,
//! `path_ids`, and `LayoutEngine`.

#![forbid(unsafe_code)]

use super::*;

fn splice_parked_nodes(
    parked: &ParkedFlatSubtree,
    parent: Option<usize>,
    text_epoch: u64,
    root_vm: impl Fn(usize) -> bool,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> usize {
    let len = parked.nodes.len();
    let new_start = nodes.len();
    nodes.reserve(len);

    let mut root_idx = 0usize;
    for pnode in parked.nodes.iter() {
        let (path, id) = match ctx.path_ids.get_key_value(pnode.path.as_str()) {
            Some((existing, &id)) => (existing.clone(), id),
            None => {
                let id = NodeId(*ctx.next_id);
                *ctx.next_id += 1;
                ctx.path_ids.insert(pnode.path.clone(), id);
                (pnode.path.clone(), id)
            }
        };
        let mut n = pnode.clone();
        n.id = id;
        n.path = path;
        n.epoch = crate::runtime::paint_keep::next_epoch();
        n.flags.set(types::NodeFlags::REBUILT, true);
        n.flags.set(types::NodeFlags::REPAINTED, true);
        if n.has_text() && n.text_epoch() != text_epoch {
            n.set_text_layout(None);
            n.set_text_epoch(0);
        }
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

    for &(k, spring) in &parked.motions {
        ctx.tables
            .set_node_motion(&mut nodes[new_start + k as usize], spring);
    }
    for &(k, hw) in &parked.hover_withins {
        ctx.tables
            .set_node_hover_within(&mut nodes[new_start + k as usize], Some(hw));
    }

    let mut m_cursor = parked.measures.len();
    for k in (0..len).rev() {
        let child_mark = taffy.begin_children();
        let c_start = if k == 0 {
            0
        } else {
            parked.child_ends[k - 1] as usize
        };
        for &c in &parked.children[c_start..parked.child_ends[k] as usize] {
            taffy.push_child(nodes[new_start + c as usize].taffy);
        }
        let measure = if m_cursor > 0 && parked.measures[m_cursor - 1].0 as usize == k {
            m_cursor -= 1;
            Some(parked.measures[m_cursor].1)
        } else {
            None
        };
        let node_idx = new_start + k;
        let (slot, _) = taffy.sync_node(
            nodes[node_idx].id.0,
            node_idx as u32,
            parked.styles[k].clone(),
            measure,
            false,
            child_mark,
            true,
        );
        nodes[node_idx].taffy = slot;
    }

    ctx.pending.push(PendingFlat {
        target: parked.key.flat_target(),
        start: new_start,
        len,
        inherited: parked.inherited,
        hover_within: parked.hover_within,
    });
    for nf in &parked.nested_flats {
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
pub(in crate::runtime::commit::memo_reuse) fn try_splice_parked_memo(
    built: &crate::memo::Built,
    el: &El,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let (deck, text_epoch) = ctx.parked?;
    if parent.is_none()
        || el.flags.has(crate::el::ElFlags::HAS_VIRTUAL)
        || built.children.has_virtual
        || built.has_retained
        || built.has_portal
        || built.has_overlay_target
        || built.has_pixels
        || built.has_surface
        || built.has_path_bind
        || ctx.frozen_texts.is_some_and(|m| !m.is_empty())
    {
        return None;
    }
    let parked = deck.get(ParkedKey::Memo(built.id))?;
    if parked.inherited != inherited
        || parked.hover_within != hover_within
        || parked.text_epoch != text_epoch
        || el.key.as_deref() != parked.nodes[0].key.as_deref()
        || !super::super::path_matches(
            parked.nodes[0].path.as_str(),
            parent_path,
            el.key.as_deref(),
            index,
        )
    {
        return None;
    }
    // Reject only paths already claimed earlier in this pass (allowing Pass 2 retries to splice
    // slots left in `taffy.by_key` by a discarded Pass 1; callers propagate `dirty = true`).
    for pnode in parked.nodes.iter() {
        if let Some(&id) = ctx.path_ids.get(pnode.path.as_str())
            && taffy.is_used_this_commit(id.0)
        {
            return None;
        }
    }
    let root_vm = el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
    let new_start = splice_parked_nodes(parked, parent, text_epoch, |_| root_vm, taffy, nodes, ctx);
    #[cfg(test)]
    deck.splices.set(deck.splices.get() + 1);
    Some(nodes[new_start].taffy)
}

/// Attempts a warm remount splice for a retained-sibling range from [`ParkedSubtrees`].
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime::commit::memo_reuse) fn try_splice_parked_sibling_range(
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
    if children_slice.is_empty() || ctx.frozen_texts.is_some_and(|m| !m.is_empty()) {
        return false;
    }
    let Some(parked) = deck.get(ParkedKey::Sibling(key)) else {
        return false;
    };
    if parked.inherited != inherited
        || parked.hover_within != hover_within
        || parked.text_epoch != text_epoch
    {
        return false;
    }
    let mut found_roots = 0usize;
    for pnode in parked.nodes.iter() {
        if let Some(&id) = ctx.path_ids.get(pnode.path.as_str())
            && taffy.is_used_this_commit(id.0)
        {
            return false;
        }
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
        Some(parent),
        text_epoch,
        |r| {
            children_slice[r]
                .flags
                .has(crate::el::ElFlags::VIRTUAL_MOUNT)
        },
        taffy,
        nodes,
        ctx,
    );
    for (k, pnode) in parked.nodes.iter().enumerate() {
        if pnode.parent().is_none() {
            taffy.push_child(nodes[new_start + k].taffy);
        }
    }
    #[cfg(test)]
    deck.splices.set(deck.splices.get() + 1);
    true
}
