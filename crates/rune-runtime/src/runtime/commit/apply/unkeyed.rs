//! Unkeyed sibling shift detection: snaps reused unkeyed `Position::Absolute` siblings whose
//! layout rect jumped when their parent's unkeyed child count changed, and emits a one-time
//! per-parent debug / `key_warnings` diagnostic when an interactive reused unkeyed sibling shifts.

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
use std::collections::BTreeSet;

use super::*;

mod cold;

#[derive(Clone, Copy)]
pub(super) struct ShiftInputs<'a> {
    pub(super) old: types::OldTreeView<'a>,
    pub(super) tree: &'a types::TreeState,
    pub(super) old_geom: types::NodeGeom<'a>,
    pub(super) new_geom: types::NodeGeom<'a>,
    pub(super) taffy: &'a LayoutEngine,
}

#[derive(Default)]
pub(super) struct UnkeyedScratch {
    pub(super) old_by_id: HashMap<NodeId, usize>,
    pub(super) abs_parents: Vec<usize>,
}

impl UnkeyedScratch {
    fn reset(&mut self) {
        self.old_by_id.clear();
        self.abs_parents.clear();
        if self.old_by_id.capacity() > 256 || self.abs_parents.capacity() > 128 {
            self.shrink_cold();
        }
    }
}

rune_core::tls::thread_local! {
    static UNKEYED_SCRATCH: std::cell::RefCell<UnkeyedScratch> =
        std::cell::RefCell::new(UnkeyedScratch::default());
}

/// Whether `summary` recorded any unkeyed `Position::Absolute` node in `tree`.
/// Runs in O(1) when `summary.unkeyed_out_of_flow` is empty (typical for in-flow trees).
#[inline]
#[doc(hidden)] pub fn has_unkeyed_abs(
    summary: &scan::TreeScanSummary,
    tree: &types::TreeState,
    taffy: &LayoutEngine,
) -> bool {
    summary
        .unkeyed_out_of_flow
        .iter()
        .any(|&i| tree.get_node(i).is_some_and(|n| taffy.style(n.taffy).position() == Position::Absolute))
}

#[inline]
fn push_parents_for_slot(
    s: usize,
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    touched: &mut Vec<usize>,
) {
    if let Some(p) = tree.parent_of(s)
        && tree.is_present(p)
    {
        touched.push(p);
    }
    if let Some(op) = old.old_parent_of(s)
        && let Some(op_n) = old.old_node(op)
        && let Some(np) = tree.index_of_id(op_n.id).filter(|&i| tree.is_present(i))
    {
        touched.push(np);
    }
}

#[cold]
#[inline(never)]
fn build_old_parent_map(old: &types::OldTreeView<'_>) -> HashMap<NodeId, usize> {
    let undo = old.undo();
    let mut map: HashMap<NodeId, usize> = HashMap::with_capacity_and_hasher(
        undo.updated_nodes.len() + undo.removed.len(),
        Default::default(),
    );
    for (s, _) in &undo.updated_nodes {
        if let Some(n) = old.old_node(*s) {
            map.entry(n.id).or_insert(*s);
        }
    }
    for (s, _, _, _, _) in &undo.removed {
        if let Some(n) = old.old_node(*s) {
            map.entry(n.id).or_insert(*s);
        }
    }
    map
}

#[allow(clippy::too_many_arguments)]
fn check_unkeyed_shifts_core(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    delta: &types::CommitDelta,
    taffy: &LayoutEngine,
    key_warnings: &mut Option<Vec<String>>,
    touched: &mut Vec<usize>,
    snap: &mut Vec<bool>,
    check_warn: bool,
    has_unkeyed_abs_hint: bool,
    unkeyed_out_of_flow: Option<&[usize]>,
) {
    snap.clear();
    if old.old_present_count() == 0
        || tree.present_count() == 0
        || !tree.topo_is_synced()
        || (!check_warn && !has_unkeyed_abs_hint)
    {
        return;
    }
    if !check_warn && let Some(oof) = unkeyed_out_of_flow && oof.is_empty() {
        return;
    }
    let undo = old.undo();
    if delta.is_empty() && undo.updated_nodes.is_empty() && undo.exiting_changed.is_empty() {
        return;
    }

    touched.clear();
    for &s in delta
        .inserted
        .iter()
        .chain(&delta.removed)
        .chain(&delta.parked)
        .chain(&delta.unparked)
    {
        push_parents_for_slot(s, old, tree, touched);
    }
    for s in delta
        .updated
        .iter()
        .copied()
        .chain(undo.updated_nodes.iter().map(|(s, _)| *s))
        .chain(undo.exiting_changed.iter().map(|&(s, _)| s))
    {
        let was_present = old.old_is_present(s);
        let now_present = tree.is_present(s);
        let was_unkeyed = was_present && old.old_node(s).is_some_and(|n| n.key.is_none());
        let now_unkeyed = now_present && tree.node(s).key.is_none();
        if was_present != now_present
            || was_unkeyed != now_unkeyed
            || old.old_parent_of(s) != tree.parent_of(s)
        {
            push_parents_for_slot(s, old, tree, touched);
        }
    }
    for &s in &delta.topo_changed {
        if old.old_parent_of(s) != tree.parent_of(s) {
            push_parents_for_slot(s, old, tree, touched);
        }
    }
    if touched.is_empty() {
        return;
    }
    if touched.len() > 1 {
        rune_core::sort::small_sort_unstable_by(touched, |a, b| a < b);
        touched.dedup();
    }

    let input = ShiftInputs { old: *old, tree, old_geom, new_geom, taffy };
    let undo_entries = undo.removed.len().saturating_add(undo.updated_nodes.len());
    UNKEYED_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        sc.abs_parents.clear();
        let filter_abs_parents = !check_warn && unkeyed_out_of_flow.is_some();
        if let Some(oof) = unkeyed_out_of_flow.filter(|_| !check_warn) {
            for &i in oof {
                if let Some(n) = tree.get_node(i)
                    && let Some(p) = n.parent()
                    && tree.is_present(p)
                    && n.key.is_none()
                    && !n.in_flow()
                    && taffy.style(n.taffy).position() == Position::Absolute
                {
                    sc.abs_parents.push(p);
                }
            }
            if sc.abs_parents.is_empty() {
                sc.reset();
                return;
            }
            if sc.abs_parents.len() > 1 {
                rune_core::sort::small_sort_unstable_by(&mut sc.abs_parents, |a, b| a < b);
                sc.abs_parents.dedup();
            }
        }

        let mut old_parent_map: Option<HashMap<NodeId, usize>> = None;
        for &new_p in touched.iter() {
            if filter_abs_parents && sc.abs_parents.binary_search(&new_p).is_err() {
                continue;
            }
            let new_pid = tree.node(new_p).id;
            let old_p = if old.old_node(new_p).is_some_and(|n| n.id == new_pid) {
                new_p
            } else if touched.len().saturating_mul(undo_entries) > 4096 {
                let map = old_parent_map.get_or_insert_with(|| build_old_parent_map(old));
                let Some(&op) = map.get(&new_pid) else { continue };
                op
            } else {
                let Some(op) = old.old_slot_by_id(new_pid, None) else { continue };
                op
            };
            if !old.old_is_present(old_p) {
                continue;
            }
            let mut oc = 0u32;
            for c in old.old_children(old_p) {
                if old.old_is_present(c) && old.old_node(c).is_some_and(|n| n.key.is_none()) {
                    oc = oc.saturating_add(1);
                }
            }
            if oc == 0 {
                continue;
            }
            let mut nc = 0u32;
            let mut has_abs = filter_abs_parents;
            for c in tree.children(new_p) {
                if !tree.is_present(c) {
                    continue;
                }
                let n = tree.node(c);
                if n.key.is_none() {
                    nc = nc.saturating_add(1);
                    if !check_warn
                        && !has_abs
                        && !n.in_flow()
                        && taffy.style(n.taffy).position() == Position::Absolute
                    {
                        has_abs = true;
                    }
                }
            }
            if nc == 0 || oc == nc || (!check_warn && !has_abs) {
                continue;
            }
            cold::check_parent_unkeyed_shift_cold(
                input,
                old_p,
                new_p,
                oc,
                nc,
                check_warn,
                &mut sc.old_by_id,
                snap,
                key_warnings,
            );
        }
        sc.reset();
    });
    touched.clear();
}

/// Detects touched parents whose unkeyed present child count changed since the previous commit,
/// snapping moved unkeyed `Position::Absolute` siblings in `snap` and emitting debug /
/// `key_warnings` diagnostics when interactive unkeyed siblings shift.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_with_summary(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    delta: &types::CommitDelta,
    taffy: &LayoutEngine,
    key_warnings: &mut Option<Vec<String>>,
    touched: &mut Vec<usize>,
    snap: &mut Vec<bool>,
    unkeyed_out_of_flow: &[usize],
) {
    let check_warn = cfg!(debug_assertions) || key_warnings.is_some();
    check_unkeyed_shifts_core(
        old,
        tree,
        old_geom,
        new_geom,
        delta,
        taffy,
        key_warnings,
        touched,
        snap,
        check_warn,
        !unkeyed_out_of_flow.is_empty(),
        Some(unkeyed_out_of_flow),
    );
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_with_abs(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    delta: &types::CommitDelta,
    taffy: &LayoutEngine,
    key_warnings: &mut Option<Vec<String>>,
    touched: &mut Vec<usize>,
    snap: &mut Vec<bool>,
    has_unkeyed_abs: bool,
) {
    let check_warn = cfg!(debug_assertions) || key_warnings.is_some();
    check_unkeyed_shifts_core(
        old,
        tree,
        old_geom,
        new_geom,
        delta,
        taffy,
        key_warnings,
        touched,
        snap,
        check_warn,
        has_unkeyed_abs,
        None,
    );
}

#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    delta: &types::CommitDelta,
    taffy: &LayoutEngine,
    key_warnings: &mut Option<Vec<String>>,
    snap: &mut Vec<bool>,
) {
    let mut touched = Vec::new();
    check_unkeyed_shifts_with_abs(old, tree, old_geom, new_geom, delta, taffy, key_warnings, &mut touched, snap, true);
}

#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_into(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    delta: &types::CommitDelta,
    taffy: &LayoutEngine,
    key_warnings: &mut Option<Vec<String>>,
    touched: &mut Vec<usize>,
    snap: &mut Vec<bool>,
) {
    check_unkeyed_shifts_with_abs(old, tree, old_geom, new_geom, delta, taffy, key_warnings, touched, snap, true);
}

/// Exercises the release-build (`!check_warn`) fast path directly under test builds.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_release(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    delta: &types::CommitDelta,
    taffy: &LayoutEngine,
    snap: &mut Vec<bool>,
) {
    check_unkeyed_shifts_release_with_abs(old, tree, old_geom, new_geom, delta, taffy, snap, true);
}

#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_release_with_abs(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    delta: &types::CommitDelta,
    taffy: &LayoutEngine,
    snap: &mut Vec<bool>,
    has_unkeyed_abs: bool,
) {
    let mut touched = Vec::new();
    let mut no_warnings = None;
    check_unkeyed_shifts_core(
        old, tree, old_geom, new_geom, delta, taffy, &mut no_warnings, &mut touched, snap, false, has_unkeyed_abs, None,
    );
}

/// Sparse release-build entry point driven by `TreeScanSummary::unkeyed_out_of_flow`.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_release_sparse(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    delta: &types::CommitDelta,
    taffy: &LayoutEngine,
    snap: &mut Vec<bool>,
    unkeyed_out_of_flow: &[usize],
) {
    let mut touched = Vec::new();
    let mut no_warnings = None;
    check_unkeyed_shifts_core(
        old,
        tree,
        old_geom,
        new_geom,
        delta,
        taffy,
        &mut no_warnings,
        &mut touched,
        snap,
        false,
        !unkeyed_out_of_flow.is_empty(),
        Some(unkeyed_out_of_flow),
    );
}

/// Isolates unkeyed-shift debug warn-once tracking on the current thread for the duration of a test.
#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub struct WarningScope(Option<(BTreeSet<String>, usize)>);

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
impl Drop for WarningScope {
    fn drop(&mut self) {
        cold::exit_scope(self.0.take());
    }
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub fn scope() -> WarningScope {
    WarningScope(cold::enter_scope())
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub fn warned_at(needle: &str) -> bool {
    cold::warned_at(needle)
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub fn warn_count() -> usize {
    cold::warn_count()
}
