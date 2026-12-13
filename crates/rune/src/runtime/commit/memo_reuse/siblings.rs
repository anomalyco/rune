//! Reusing eligible flattened sibling spans around a single keyed, fixed-footprint, non-input
//! [`RetainedRegion`](crate::RetainedRegion) child inside a warm [`memo`](crate::memo).

use super::*;

/// Cache key for one contiguous eligible sibling range inside a memoized [`crate::memo::Built`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SiblingSpanKey {
    pub(crate) built_id: u64,
    pub(crate) range_idx: u8,
}

/// Destination table for a [`PendingFlat`] entry recorded during flattening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlatTarget {
    Memo(u64),
    List(u64),
    Sibling(SiblingSpanKey),
}

/// Outcome of attempting to reuse or warm-splice a retained-sibling range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum SiblingReuse {
    Miss,
    Live,
    Parked,
}

/// Attempts to reuse the committed flattened nodes for one contiguous same-path sibling range
/// `children_slice` (`first_child_idx..first_child_idx + children_slice.len()`) under `parent`.
///
/// Validates bounds, node ids, inherited flatten state, Taffy slot reuse, pixel aspect ratios,
/// exact preorder structure, and every direct child's key and path before mutating `nodes`,
/// `taffy`, or `ctx`. Emits one single-root [`ReusedSpan`] per direct child so downstream `apply`,
/// `scan_new_tree`, `clean_apply_spans`, and unkeyed-shift invariants stay identical to full memo
/// reuse.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn try_reuse_sibling_range(
    key: SiblingSpanKey,
    children_slice: &[El],
    first_child_idx: usize,
    parent: usize,
    parent_path: &str,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    allow_live: bool,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> SiblingReuse {
    if children_slice.is_empty() {
        return SiblingReuse::Miss;
    }
    let committed_siblings = allow_live.then_some(ctx.committed_siblings).flatten();
    let Some(flat) = committed_siblings.and_then(|m| m.get(&key)) else {
        return if super::parked::try_splice_parked_sibling_range(
            key,
            children_slice,
            first_child_idx,
            parent,
            parent_path,
            inherited,
            hover_within,
            taffy,
            nodes,
            ctx,
        ) {
            SiblingReuse::Parked
        } else {
            SiblingReuse::Miss
        };
    };
    let Some(end) = flat.start.checked_add(flat.len) else {
        return SiblingReuse::Miss;
    };
    if flat.len == 0 || end > ctx.old_present_len || end > ctx.old_nodes.len() {
        return SiblingReuse::Miss;
    }
    if flat.inherited != inherited || flat.hover_within != hover_within {
        return SiblingReuse::Miss;
    }
    let old_slice = &ctx.old_nodes[flat.start..end];
    if old_slice[0].is_moved_stub()
        || old_slice[0].path.is_empty()
        || old_slice[0].id != flat.root_id
        || old_slice[flat.len - 1].id != flat.last_id
    {
        return SiblingReuse::Miss;
    }
    let Some(old_parent) = old_slice[0].parent() else {
        return SiblingReuse::Miss;
    };
    if old_parent >= flat.start {
        return SiblingReuse::Miss;
    }
    let mut found_roots = 0usize;
    for (k, old) in old_slice.iter().enumerate() {
        if old.is_moved_stub()
            || old.path.is_empty()
            || old.is_secure()
            || old.input.is_some()
            || old.has_table_overflow()
            || old.glide_layout().is_some()
            || !taffy.can_reuse(old.id.0, old.taffy)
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
        match old.parent() {
            Some(p) if p == old_parent => {
                let Some(child_el) = children_slice.get(found_roots) else {
                    return SiblingReuse::Miss;
                };
                if child_el.key.as_deref() != old.key.as_deref()
                    || !super::path_matches(
                        old.path.as_str(),
                        parent_path,
                        child_el.key.as_deref(),
                        first_child_idx + found_roots,
                    )
                {
                    return SiblingReuse::Miss;
                }
                found_roots += 1;
            }
            Some(p) if p >= flat.start && p < flat.start + k => {}
            _ => return SiblingReuse::Miss,
        }
    }
    if found_roots != children_slice.len() {
        return SiblingReuse::Miss;
    }

    let new_start = nodes.len();
    let can_move = ctx.committing;
    let mut cur_child = 0usize;
    let mut cur_span_new = new_start;
    let mut cur_span_old = flat.start;
    for k in 0..flat.len {
        let new_idx = new_start + k;
        let old_idx = flat.start + k;
        let old_p = ctx.old_nodes[old_idx].parent();
        let is_root = old_p == Some(old_parent);
        if is_root && k > 0 {
            ctx.reused.push(ReusedSpan {
                new_start: cur_span_new,
                old_start: cur_span_old,
                len: new_idx - cur_span_new,
                same_path: true,
                moved: can_move,
            });
            cur_span_new = new_idx;
            cur_span_old = old_idx;
        }
        let child_el = if is_root {
            let el = &children_slice[cur_child];
            cur_child += 1;
            el
        } else {
            &children_slice[cur_child - 1]
        };
        let slot_taffy = ctx.old_nodes[old_idx].taffy;
        if is_root {
            taffy.push_child(slot_taffy);
        }
        taffy.reuse_slot(slot_taffy, new_idx as u32);
        let n = if can_move {
            let mut n = Node::take_moved(&mut ctx.old_nodes[old_idx]);
            n.set_scale_track(false);
            n.set_group_fade(false);
            n.set_virtual_mount(is_root && child_el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT));
            n.set_parent(if is_root {
                Some(parent)
            } else {
                old_p.map(|p| new_start + (p - flat.start))
            });
            n.target = [0.0; 4];
            n.local = MRect::ZERO;
            n.clear_inset();
            n
        } else {
            let old = &ctx.old_nodes[old_idx];
            super::clone_reused_node(
                old,
                usize::from(!is_root),
                new_start,
                flat.start,
                Some(parent),
                child_el,
                old.id,
                None,
            )
        };
        nodes.push(n);
    }
    ctx.reused.push(ReusedSpan {
        new_start: cur_span_new,
        old_start: cur_span_old,
        len: (new_start + flat.len) - cur_span_new,
        same_path: true,
        moved: can_move,
    });
    ctx.old_cursor = end;
    SiblingReuse::Live
}

/// Rebases `flattened_siblings` across `reused` (sorted, non-zero, pairwise-disjoint by
/// `old_start`). A sibling range may span multiple adjacent direct-child `ReusedSpan`s (after
/// sibling reuse, isolated retained splicing, or virtual remount), so it survives whenever
/// contiguous `same_path` spans cover the entire range with one uniform index delta.
pub(super) fn rebase_flattened_siblings(
    map: &mut crate::runtime::HashMap<SiblingSpanKey, FlattenedMemo>,
    reused: &[ReusedSpan],
) {
    if map.is_empty() {
        return;
    }
    map.retain(|_, flat| {
        let Some(flat_end) = flat.start.checked_add(flat.len) else {
            return false;
        };
        let idx = reused.partition_point(|s| s.old_start <= flat.start);
        if idx == 0 {
            return false;
        }
        let first = &reused[idx - 1];
        if !first.same_path || flat.start >= first.old_start + first.len {
            return false;
        }
        let new_start = first.new_start + (flat.start - first.old_start);
        let mut cur_old_end = first.old_start + first.len;
        let mut cur_new_end = first.new_start + first.len;
        let mut next_idx = idx;
        while cur_old_end < flat_end {
            let Some(next) = reused.get(next_idx) else {
                return false;
            };
            if !next.same_path || next.old_start != cur_old_end || next.new_start != cur_new_end {
                return false;
            }
            cur_old_end = next.old_start + next.len;
            cur_new_end = next.new_start + next.len;
            next_idx += 1;
        }
        flat.start = new_start;
        true
    });
}

/// Rebases `flattened_siblings` after `prune_exited` compacts `nodes`.
pub(super) fn on_prune_siblings(
    map: &mut crate::runtime::HashMap<SiblingSpanKey, FlattenedMemo>,
    remap: &[Option<usize>],
) {
    map.retain(|_, flat| {
        let Some(new_start) = remap.get(flat.start).copied().flatten() else {
            return false;
        };
        let Some(new_last) = remap.get(flat.start + flat.len - 1).copied().flatten() else {
            return false;
        };
        if new_last + 1 != new_start + flat.len {
            return false;
        }
        flat.start = new_start;
        true
    });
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
pub(in crate::runtime) fn take_retained_sibling_candidate(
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
pub(in crate::runtime) fn attach_retained_sibling_plan(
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

#[cfg(test)]
#[path = "siblings_tests.rs"]
mod tests;
