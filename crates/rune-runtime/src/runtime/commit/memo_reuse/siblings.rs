//! Reusing eligible flattened sibling spans around a single keyed, fixed-footprint, non-input
//! [`RetainedRegion`](crate::RetainedRegion) child inside a warm [`memo`](crate::memo).

use super::*;

/// Cache key for one contiguous eligible sibling range inside a memoized [`crate::memo::Built`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct SiblingSpanKey {
    #[doc(hidden)] pub built_id: u64,
    #[doc(hidden)] pub range_idx: u8,
}

/// Destination table for a [`PendingFlat`] entry recorded during flattening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FlatTarget {
    Memo(u64),
    List(u64),
    Sibling(SiblingSpanKey),
}

/// Cached sparse-slot descriptor for one contiguous eligible sibling range inside a memo.
#[doc(hidden)] pub struct FlattenedSiblingSpan {
    #[doc(hidden)] pub roots: rune_core::SmallVec<types::NodeSlot, 4>,
    #[doc(hidden)] pub node_count: usize,
    #[doc(hidden)] pub root_ids: rune_core::SmallVec<u64, 4>,
    #[doc(hidden)] pub inherited: InheritedFlatten,
    #[doc(hidden)] pub hover_within: Option<(Anim, Anim)>,
    #[doc(hidden)] pub flags: u8,
}

/// Outcome of attempting to reuse or warm-splice a retained-sibling range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SiblingReuse {
    Miss,
    Live,
    Parked,
}

/// Attempts to reuse the committed flattened nodes in place for one contiguous same-path sibling
/// range `children_slice` (`first_child_idx..first_child_idx + children_slice.len()`) under
/// `parent`.
///
/// Validates root liveness, node ids, inherited flatten state, Taffy slot reuse, pixel aspect
/// ratios, shared prior parent, total node count, and every direct child's key and path before
/// mutating `taffy`, `tree`, or `ctx`. Pushes each reused direct root onto `taffy`'s current
/// child list; callers read the root slots from `ctx.committed_siblings` (on `Live`) or
/// `ctx.parked` (on `Parked`) to pass to `TreeState::replace_children`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_reuse_sibling_range(
    key: SiblingSpanKey,
    children_slice: &[El],
    first_child_idx: usize,
    parent: types::NodeSlot,
    parent_path: &str,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    allow_live: bool,
    taffy: &mut LayoutEngine,
    tree: &mut types::TreeState,
    delta: &mut types::CommitDelta,
    undo: &mut types::CommitUndo,
    ctx: &mut MemoFlattenCtx<'_>,
) -> SiblingReuse {
    if children_slice.is_empty() || !ctx.committing {
        return SiblingReuse::Miss;
    }
    let committed_siblings = allow_live.then_some(ctx.committed_siblings).flatten();
    let Some(span) = committed_siblings.and_then(|m| m.get(&key)) else {
        return if super::parked::try_splice_parked_sibling_range(
            key,
            children_slice,
            first_child_idx,
            parent,
            parent_path,
            inherited,
            hover_within,
            taffy,
            tree,
            delta,
            undo,
            ctx,
        ) {
            SiblingReuse::Parked
        } else {
            SiblingReuse::Miss
        };
    };
    if span.node_count == 0
        || span.roots.len() != children_slice.len()
        || span.roots.len() != span.root_ids.len()
        || span.inherited != inherited
        || span.hover_within != hover_within
    {
        return SiblingReuse::Miss;
    }

    let mut old_parent: Option<types::NodeSlot> = None;
    let mut visited = 0usize;
    let mut to_mutate: rune_core::SmallVec<(types::NodeSlot, bool, bool), 4> =
        rune_core::SmallVec::new();

    for (ri, (&root, &root_id)) in span.roots.iter().zip(span.root_ids.iter()).enumerate() {
        if ctx.scope_parent == Some(root)
            || !tree.is_present(root)
            || (ri > 0 && span.roots[..ri].contains(&root))
        {
            return SiblingReuse::Miss;
        }
        let rnode = tree.node(root);
        let Some(rp) = rnode.parent() else {
            return SiblingReuse::Miss;
        };
        if let Some(op) = old_parent {
            if op != rp {
                return SiblingReuse::Miss;
            }
        } else {
            old_parent = Some(rp);
        }
        if rnode.id.0 != root_id {
            return SiblingReuse::Miss;
        }
        let child_el = &children_slice[ri];
        if child_el.key.as_deref() != rnode.key.as_deref()
            || !super::path_matches(
                rnode.path.as_str(),
                parent_path,
                child_el.key.as_deref(),
                first_child_idx + ri,
            )
        {
            return SiblingReuse::Miss;
        }
        let root_vm = child_el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
        for s in tree.walk_present_from(root) {
            visited += 1;
            if visited > span.node_count || !tree.is_present(s) {
                return SiblingReuse::Miss;
            }
            let old = tree.node(s);
            let sid = SlotId(s as u32);
            if old.path.is_empty()
                || old.taffy != sid
                || old.is_secure()
                || old.input.is_some()
                || old.has_table_overflow()
                || taffy.is_slot_exiting(sid)
                || !taffy.can_reuse(old.id.0, sid)
            {
                return SiblingReuse::Miss;
            }
            if !old.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| {
                old.vis
                    .pixels
                    .as_ref()
                    .is_some_and(|p| super::super::flatten::pixel_ratio(p) == r)
            }) {
                return SiblingReuse::Miss;
            }
            let want_vm = s == root && root_vm;
            let state_changed = old.virtual_mount() != want_vm;
            if state_changed || old.rebuilt() || old.repainted() {
                to_mutate.push((s, want_vm, state_changed));
            }
        }
    }
    if visited != span.node_count {
        return SiblingReuse::Miss;
    }

    for &root in &span.roots {
        taffy.push_child(SlotId(root as u32));
        for s in tree.walk_present_from(root) {
            taffy.reuse_slot(SlotId(s as u32), s as u32);
        }
    }
    for (s, want_vm, push_delta) in to_mutate.iter().copied() {
        tree.record_commit_flags(s, undo, push_delta.then_some(&mut *delta));
        let n = tree.node_mut(s);
        if push_delta {
            n.set_virtual_mount(want_vm);
        }
        n.clear_commit_marks();
    }
    ctx.reused_count += span.node_count;
    SiblingReuse::Live
}

#[inline]
fn path_eq_or_under(path: &str, ancestor: &str) -> bool {
    path == ancestor
        || path
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether a freshly built [`RetainedRegion`](crate::RetainedRegion) child subtree uses features
/// (nested retention, text inputs, IME cursor, secure/redacted content, portals, or virtual lists)
/// that disqualify enclosing warm-memo sibling reuse on this pass.
fn retained_output_blocks_sibling_reuse(el: &El) -> bool {
    use crate::el::ElFlags;
    if el.flags.has(ElFlags::IME_CURSOR)
        || el.flags.has(ElFlags::HAS_VIRTUAL)
        || el.text.as_ref().is_some_and(|t| t.redacted)
    {
        return true;
    }
    if let Some(c) = el.cold.get()
        && (c.retained.is_some()
            || c.input.is_some()
            || c.a11y.secure
            || c.portal.is_some()
            || c.virtual_estimate.is_some()
            || c.virtual_items.is_some())
    {
        return true;
    }
    if let Some(shared) = el.memo_children()
        && (shared.has_retained
            || shared.focused_input
            || shared.has_virtual
            || shared.has_portal
            || shared.has_overlay_target
            || shared
                .children
                .iter()
                .any(retained_output_blocks_sibling_reuse))
    {
        return true;
    }
    el.children.iter().any(retained_output_blocks_sibling_reuse)
}

/// Returns the cached [`crate::memo::Built`] for `el` before `expand_memo` if it carries a
/// retained-sibling plan and its placeholder root still matches the cached root.
#[doc(hidden)] pub fn take_retained_sibling_candidate(
    el: &El,
    allow: bool,
) -> Option<crate::memo::BuiltRc> {
    allow
        .then(|| {
            el.memo_built_rc()
                .filter(|b| b.retained_siblings.is_some() && super::same_root_el(el, b, false))
        })
        .flatten()
}

/// Runtime gate attaching `built` onto expanded container `el` when the single fixed retained
/// child expanded cleanly without focus, duplicates, nested retention, inputs, or secure content.
#[doc(hidden)] pub fn attach_retained_sibling_plan(
    el: &mut El,
    path: &str,
    built: crate::memo::BuiltRc,
    focused: Option<&str>,
    retained: &crate::memo::retained::RetainedRegistry,
) {
    let Some(plan) = built.retained_siblings.as_deref() else {
        return;
    };
    let r_idx = plan.retained_idx as usize;
    if el.children.len() != built.children.children.len()
        || retained.is_staged_duplicate(plan.retained_id)
    {
        return;
    }
    let Some(host) = el.children.get(r_idx) else {
        return;
    };
    if host.children.len() != 1 || host.key.as_deref().is_none() {
        return;
    }
    let retained_path = node_path(path, host.key.as_deref(), r_idx);
    if retained.has_staged_under(&retained_path)
        || focused.is_some_and(|f| path_eq_or_under(f, &retained_path))
        || retained_output_blocks_sibling_reuse(&host.children[0])
    {
        return;
    }
    el.cold_mut().expanded_memo = Some(built);
}
