//! Shared partial-commit entry, unmounted-interior pruning, and spine-bounds snapshotting for the
//! unified in-place [`RetainedRegion`](crate::RetainedRegion) splice path.

use super::*;

/// Collects every dirty plan's host container and snapshotted pre-splice interior slots, saves
/// pre-commit [`TreeState`](types::TreeState) scalar counters into `undo`, clears `delta`, and
/// enters [`LayoutEngine::begin_partial_commit`].
///
/// Callers must close the partial commit with `taffy.abort_partial_commit()` on fallback, or leave
/// `taffy` in `CommitPhase::PartialFlattening` with `Measured.commit_phase = Partial` so
/// `finalize_apply` finishes it after marking exiting slots (or `discard_measured` aborts it).
#[inline(never)]
pub(super) fn begin_partial_commit(
    taffy: &mut LayoutEngine,
    tree: &types::TreeState,
    plans: &[SplicePlan],
    dirty_slots: &mut Vec<usize>,
    undo: &mut types::CommitUndo,
    delta: &mut types::CommitDelta,
) {
    dirty_slots.clear();
    for plan in plans {
        dirty_slots.push(plan.container_slot);
        dirty_slots.extend_from_slice(&plan.old_interior);
    }
    tree.save_commit_scalars(undo);
    delta.clear();
    taffy.begin_partial_commit(dirty_slots.iter().map(|&s| SlotId(s as u32)));
}

/// Removes every previously present interior slot of a spliced container (in reverse pre-order so
/// children detach before parents) that was neither re-mounted during flattening nor marked
/// `EXITING`.
#[inline(never)]
pub(super) fn remove_unmounted_interior(
    taffy: &LayoutEngine,
    tree: &mut types::TreeState,
    container_slot: usize,
    old_interior: &[usize],
    undo: &mut types::CommitUndo,
    delta: &mut types::CommitDelta,
) {
    for &s in old_interior.iter().rev() {
        debug_assert_ne!(s, container_slot);
        let sid = SlotId(s as u32);
        if !taffy.is_slot_mounted(sid) && !taffy.is_slot_exiting(sid) {
            tree.remove_slot(s, undo, delta);
        }
    }
}

/// Snapshots `(slot, old_local, old_target)` for strict spine ancestors of `plans` and up to
/// [`super::MAX_CHECKED_SIBLINGS`] of their direct present non-spine children prior to a full
/// root-down solve fallback. Returns `true` if the sibling count exceeded `MAX_CHECKED_SIBLINGS`.
#[cold]
#[inline(never)]
pub(super) fn snapshot_spine_bounds(
    tree: &types::TreeState,
    plans: &[SplicePlan],
    on_spine: &[bool],
    spine_nodes: &mut Vec<(usize, MRect, [f32; 4])>,
    spine_siblings: &mut Vec<(usize, MRect, [f32; 4])>,
    get_bounds: impl Fn(usize) -> (MRect, [f32; 4]),
) -> bool {
    spine_nodes.clear();
    spine_siblings.clear();
    for plan in plans {
        let mut cur = tree.parent_of(plan.container_slot);
        while let Some(p) = cur {
            if spine_nodes.iter().any(|&(s, _, _)| s == p) {
                break;
            }
            let (local, target) = get_bounds(p);
            spine_nodes.push((p, local, target));
            cur = tree.parent_of(p);
        }
    }
    for &(p, _, _) in spine_nodes.iter() {
        for c in tree.children(p) {
            if !tree.is_present(c) || on_spine.get(c).copied().unwrap_or(false) {
                continue;
            }
            if spine_siblings.len() < super::MAX_CHECKED_SIBLINGS {
                let (local, target) = get_bounds(c);
                spine_siblings.push((c, local, target));
            } else {
                return true;
            }
        }
    }
    false
}
