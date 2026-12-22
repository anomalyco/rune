//! Unkeyed sibling shift detection: snaps reused unkeyed `Position::Absolute` siblings whose
//! layout rect jumped when their parent's unkeyed child count changed, and emits a one-time
//! per-parent debug / `key_warnings` diagnostic when an interactive reused unkeyed sibling shifts.

use std::cell::{Cell, RefCell};
#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
use std::collections::BTreeSet;
use std::ops::{Deref, DerefMut};

use super::*;
use crate::runtime::rest::{
    hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook, shrink_clear, shrink_map,
};

mod cold;

#[derive(Clone, Copy)]
pub(super) struct ShiftInputs<'a> {
    pub(super) old: types::OldTreeView<'a>,
    pub(super) tree: &'a types::TreeState,
    pub(super) old_geom: types::NodeGeom<'a>,
    pub(super) new_geom: types::NodeGeom<'a>,
    pub(super) taffy: &'a LayoutEngine,
}

/// Epoch-guarded thread-local scratch contract shared with `scan` and `anchor::layout::deferred`.
pub(crate) trait PooledScratch: Default + 'static {
    fn clear(&mut self);
    fn has_capacity(&self) -> bool;
    /// Clears, applies steady-state capacity caps, and reports whether any capacity remains.
    fn cap(&mut self) -> bool;
    /// Clears, shrinks to active trim floors, and reports whether any capacity remains.
    fn trim(&mut self) -> bool;
}

/// Thread-local single-slot scratch descriptor using `try_with` / `try_borrow_mut`,
/// `Option::take`, rest/trim epoch tracking, and outer-`Option` drop outside any TLS borrow.
pub(crate) struct PooledScratchPool<T: PooledScratch> {
    pub(crate) slot: &'static rune_core::tls::LocalKey<RefCell<Option<T>>>,
    pub(crate) epoch: &'static rune_core::tls::LocalKey<Cell<u64>>,
    pub(crate) registered: &'static rune_core::tls::LocalKey<Cell<bool>>,
    pub(crate) on_trim: fn(),
    pub(crate) on_rest: fn(),
}

impl<T: PooledScratch> Clone for PooledScratchPool<T> {
    #[inline(always)]
    fn clone(&self) -> Self { *self }
}

impl<T: PooledScratch> Copy for PooledScratchPool<T> {}

/// RAII checkout guard that discards on unwind, contention, or stale epoch and parks outside TLS borrows.
pub(crate) struct PooledScratchGuard<T: PooledScratch> {
    scratch: T,
    rest_epoch: Option<u64>,
    pool: PooledScratchPool<T>,
}

impl<T: PooledScratch> Deref for PooledScratchGuard<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T { &self.scratch }
}

impl<T: PooledScratch> DerefMut for PooledScratchGuard<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T { &mut self.scratch }
}

impl<T: PooledScratch> Drop for PooledScratchGuard<T> {
    fn drop(&mut self) {
        let Some(expected_epoch) = self.rest_epoch else { return };
        if std::thread::panicking() || !self.scratch.has_capacity() { return; }
        let stale_epoch = expected_epoch.wrapping_add(1);
        if self.pool.epoch.try_with(Cell::get).unwrap_or(stale_epoch) != expected_epoch { return; }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.cap() {
            self.pool.park(scratch, expected_epoch);
        }
    }
}

#[cold]
#[inline(never)]
fn register_pool_hooks(on_trim: fn(), on_rest: fn()) {
    register_thread_trim_hook(on_trim);
    register_thread_rest_hook(on_rest);
}

impl<T: PooledScratch> PooledScratchPool<T> {
    #[inline]
    pub(crate) fn ensure_hooks(self) {
        if !self.registered.try_with(|flag| flag.replace(true)).unwrap_or(true) {
            register_pool_hooks(self.on_trim, self.on_rest);
        }
    }

    #[inline]
    fn take_slot(self) -> Option<T> {
        self.slot
            .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut s| s.take()))
            .ok()
            .flatten()
    }

    #[inline]
    fn bump_epoch(self) -> Option<u64> {
        self.epoch
            .try_with(|epoch| {
                let next = epoch.get().wrapping_add(1);
                epoch.set(next);
                next
            })
            .ok()
    }

    pub(crate) fn park(self, scratch: T, expected_epoch: u64) {
        let stale_epoch = expected_epoch.wrapping_add(1);
        let mut incoming = Some(scratch);
        self.slot
            .try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut()
                    && slot.is_none()
                    && self.epoch.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
                {
                    *slot = incoming.take();
                }
            })
            .ok();
        drop(incoming);
    }

    pub(crate) fn trim(self) {
        let epoch = self.bump_epoch();
        let Some(mut scratch) = self.take_slot() else { return };
        let Some(epoch) = epoch else {
            drop(scratch);
            return;
        };
        if scratch.trim() {
            self.park(scratch, epoch);
        }
    }

    pub(crate) fn release(self) {
        self.bump_epoch();
        let evicted = self.take_slot();
        drop(evicted);
    }

    #[inline]
    pub(crate) fn checkout(self) -> PooledScratchGuard<T> {
        self.ensure_hooks();
        let (mut scratch, rest_epoch) = self
            .slot
            .try_with(|cell| {
                let Ok(mut slot) = cell.try_borrow_mut() else {
                    return (T::default(), None);
                };
                let scratch = slot.take().unwrap_or_default();
                let epoch = self.epoch.try_with(Cell::get).ok();
                (scratch, epoch)
            })
            .unwrap_or_else(|_| (T::default(), None));
        scratch.clear();
        PooledScratchGuard { scratch, rest_epoch, pool: self }
    }
}

const UNKEYED_OLD_BY_ID_MAX_CAP: usize = 256;
const UNKEYED_OLD_PARENT_MAX_CAP: usize = 512;
const UNKEYED_ABS_MAX_CAP: usize = 128;
const UNKEYED_TRIM_CAP: usize = 32;

#[derive(Default)]
pub(super) struct UnkeyedScratch {
    pub(super) old_by_id: HashMap<NodeId, usize>,
    pub(super) old_parent_map: HashMap<NodeId, usize>,
    pub(super) abs_parents: Vec<usize>,
}

impl PooledScratch for UnkeyedScratch {
    #[inline]
    fn clear(&mut self) {
        self.old_by_id.clear();
        self.old_parent_map.clear();
        self.abs_parents.clear();
    }

    #[inline]
    fn has_capacity(&self) -> bool {
        self.old_by_id.capacity() > 0
            || self.old_parent_map.capacity() > 0
            || self.abs_parents.capacity() > 0
    }

    fn cap(&mut self) -> bool {
        self.clear();
        let id_bound = hash_usable_cap(UNKEYED_OLD_BY_ID_MAX_CAP);
        if self.old_by_id.capacity() > id_bound || self.abs_parents.capacity() > UNKEYED_ABS_MAX_CAP {
            self.shrink_cold();
        }
        if self.old_by_id.capacity() > id_bound {
            self.old_by_id = HashMap::default();
        }
        if self.abs_parents.capacity() > UNKEYED_ABS_MAX_CAP {
            self.abs_parents = Vec::new();
        }
        shrink_map(&mut self.old_parent_map, UNKEYED_OLD_PARENT_MAX_CAP);
        if self.old_parent_map.capacity() > hash_usable_cap(UNKEYED_OLD_PARENT_MAX_CAP) {
            self.old_parent_map = HashMap::default();
        }
        self.has_capacity()
    }

    fn trim(&mut self) -> bool {
        self.clear();
        let hash_bound = hash_usable_cap(UNKEYED_TRIM_CAP);
        shrink_map(&mut self.old_by_id, UNKEYED_TRIM_CAP);
        if self.old_by_id.capacity() > hash_bound {
            self.old_by_id = HashMap::default();
        }
        shrink_map(&mut self.old_parent_map, UNKEYED_TRIM_CAP);
        if self.old_parent_map.capacity() > hash_bound {
            self.old_parent_map = HashMap::default();
        }
        shrink_clear(&mut self.abs_parents, UNKEYED_TRIM_CAP);
        if self.abs_parents.capacity() > UNKEYED_TRIM_CAP {
            self.abs_parents = Vec::new();
        }
        self.has_capacity()
    }
}

rune_core::tls::thread_local! {
    static UNKEYED_SCRATCH: RefCell<Option<UnkeyedScratch>> = const { RefCell::new(None) };
    static UNKEYED_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static UNKEYED_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn trim_unkeyed_scratch() { unkeyed_pool().trim(); }
fn release_unkeyed_scratch() { unkeyed_pool().release(); }

#[inline(always)]
fn unkeyed_pool() -> PooledScratchPool<UnkeyedScratch> {
    PooledScratchPool {
        slot: &UNKEYED_SCRATCH,
        epoch: &UNKEYED_REST_EPOCH,
        registered: &UNKEYED_HOOKS_REGISTERED,
        on_trim: trim_unkeyed_scratch,
        on_rest: release_unkeyed_scratch,
    }
}

#[inline]
fn with_unkeyed_scratch<R>(f: impl FnOnce(&mut UnkeyedScratch) -> R) -> R {
    let mut guard = unkeyed_pool().checkout();
    let out = f(&mut guard);
    drop(guard);
    out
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
fn fill_old_parent_map(old: &types::OldTreeView<'_>, map: &mut HashMap<NodeId, usize>) {
    map.clear();
    let undo = old.undo();
    map.reserve(undo.updated_nodes.len().saturating_add(undo.removed.len()));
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
    with_unkeyed_scratch(|sc| {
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
                return;
            }
            if sc.abs_parents.len() > 1 {
                rune_core::sort::small_sort_unstable_by(&mut sc.abs_parents, |a, b| a < b);
                sc.abs_parents.dedup();
            }
        }

        let mut old_parent_map_ready = false;
        for &new_p in touched.iter() {
            if filter_abs_parents && sc.abs_parents.binary_search(&new_p).is_err() {
                continue;
            }
            let new_pid = tree.node(new_p).id;
            let old_p = if old.old_node(new_p).is_some_and(|n| n.id == new_pid) {
                new_p
            } else if touched.len().saturating_mul(undo_entries) > 4096 {
                if !old_parent_map_ready {
                    fill_old_parent_map(old, &mut sc.old_parent_map);
                    old_parent_map_ready = true;
                }
                let Some(&op) = sc.old_parent_map.get(&new_pid) else { continue };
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

#[cfg(test)]
#[path = "scratch_rest_fast_tests.rs"]
mod scratch_rest_fast_tests;
