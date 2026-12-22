//! Coalesced per-parent UI Automation `StructureChanged` tracking and pooled per-commit
//! change scratch for [`super::changes`].

use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use rune_core::fx::{FxHashMap, FxHashSet};
use rune_core::rest_hooks::{
    hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook,
};
use rune_core::tls::thread_local;
use rune_win32::Win32::UI::Accessibility::{
    StructureChangeType_ChildAdded, StructureChangeType_ChildRemoved,
    StructureChangeType_ChildrenInvalidated,
};

use crate::{
    A11yTree, FilterResult, NodeId, NodeRef, common_filter as filter,
    common_filter_with_root_exception as filter_with_root_exception,
};

use super::context::Context;
use super::node::runtime_id_from_node_id;
use super::util::{QueuedEvent, clear_and_cap_vec};

pub(super) const ACTIVE_TRIM_CAP: usize = 64;
pub(super) const MAX_RETAINED_CAP: usize = 512;
pub(super) const MAX_POOLED_SELECTION_ENTRIES: usize = 4;

#[inline]
fn clear_and_cap_set<K: Eq + Hash>(set: &mut FxHashSet<K>, cap: usize) -> usize {
    set.clear();
    let limit = hash_usable_cap(cap);
    if set.capacity() > limit {
        set.shrink_to(cap);
        if set.capacity() > limit {
            *set = FxHashSet::default();
        }
    }
    set.capacity()
}

#[inline]
fn clear_and_cap_map<K: Eq + Hash, V>(map: &mut FxHashMap<K, V>, cap: usize) -> usize {
    map.clear();
    let limit = hash_usable_cap(cap);
    if map.capacity() > limit {
        map.shrink_to(cap);
        if map.capacity() > limit {
            *map = FxHashMap::default();
        }
    }
    map.capacity()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StructureChange {
    ChildAdded(NodeId),
    ChildRemoved(NodeId),
    ChildrenInvalidated,
}

#[derive(Default)]
pub(super) struct StructureTracker {
    /// Nodes added or transitioning from excluded to included in this update; suppresses redundant
    /// nested `StructureChanged` events on newly exposed containers.
    pub(super) newly_included: FxHashSet<NodeId>,
    /// Coalesced per-parent UIA structure changes flushed in `finish()`: one single add/remove
    /// emits `ChildAdded` / `ChildRemoved`; any second change, mixed add+remove, or reorder
    /// collapses into a single `ChildrenInvalidated` on the parent so bulk updates never flood UIA.
    pub(super) changed: FxHashMap<NodeId, StructureChange>,
    pub(super) order: Vec<NodeId>,
}

impl StructureTracker {
    pub(super) fn clear(&mut self) {
        self.newly_included.clear();
        self.changed.clear();
        self.order.clear();
    }

    pub(super) fn clear_and_cap(&mut self, cap: usize) -> usize {
        clear_and_cap_set(&mut self.newly_included, cap)
            | clear_and_cap_map(&mut self.changed, cap)
            | clear_and_cap_vec(&mut self.order, cap)
    }

    pub(super) fn record(&mut self, parent_id: NodeId, change: StructureChange) {
        match self.changed.get_mut(&parent_id) {
            Some(existing) if *existing == change => {}
            Some(existing) => *existing = StructureChange::ChildrenInvalidated,
            None => {
                self.changed.insert(parent_id, change);
                self.order.push(parent_id);
            }
        }
    }

    pub(super) fn record_child_added(&mut self, node: &NodeRef<'_>) {
        self.newly_included.insert(node.id());
        if let Some(parent) = node.filtered_parent(&filter_with_root_exception) {
            self.record(parent.id(), StructureChange::ChildAdded(node.id()));
        }
    }

    pub(super) fn record_child_removed(&mut self, old_node: &NodeRef<'_>) {
        if let Some(parent) = old_node.filtered_parent(&filter_with_root_exception) {
            self.record(parent.id(), StructureChange::ChildRemoved(old_node.id()));
        }
    }

    pub(super) fn record_became_excluded(
        &mut self,
        old_node: &NodeRef<'_>,
        new_filter: FilterResult,
    ) {
        if new_filter == FilterResult::ExcludeNode
            && old_node.filtered_children(&filter).next().is_some()
        {
            if let Some(parent) = old_node.filtered_parent(&filter_with_root_exception) {
                self.record(parent.id(), StructureChange::ChildrenInvalidated);
            }
        } else {
            self.record_child_removed(old_node);
        }
    }

    pub(super) fn record_became_included(
        &mut self,
        old_filter: FilterResult,
        new_node: &NodeRef<'_>,
    ) {
        self.newly_included.insert(new_node.id());
        if let Some(parent) = new_node.filtered_parent(&filter_with_root_exception) {
            let change = if old_filter == FilterResult::ExcludeNode
                && new_node.filtered_children(&filter).next().is_some()
            {
                StructureChange::ChildrenInvalidated
            } else {
                StructureChange::ChildAdded(new_node.id())
            };
            self.record(parent.id(), change);
        }
    }

    pub(super) fn record_wrapper_visibility(
        &mut self,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
        old_filter: FilterResult,
        new_filter: FilterResult,
    ) {
        let (target, shown) = match (old_filter, new_filter) {
            (FilterResult::ExcludeNode, FilterResult::ExcludeSubtree) => (old_node, false),
            (FilterResult::ExcludeSubtree, FilterResult::ExcludeNode) => (new_node, true),
            _ => return,
        };
        let Some(parent) = target.filtered_parent(&filter_with_root_exception) else {
            return;
        };
        let mut kids = target.filtered_children(&filter).map(|c| c.id());
        let Some(first) = kids.next() else {
            return;
        };
        let change = if kids.next().is_some() {
            StructureChange::ChildrenInvalidated
        } else if shown {
            StructureChange::ChildAdded(first)
        } else {
            StructureChange::ChildRemoved(first)
        };
        self.record(parent.id(), change);
    }

    /// Diffs a container's filtered children against `old_node` and records the minimal change on
    /// `visible_parent_id` (skipping work in O(1) once `visible_parent_id` is already invalidated).
    pub(super) fn record_children_diff(
        &mut self,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
        visible_parent_id: NodeId,
    ) {
        if self.changed.get(&visible_parent_id) == Some(&StructureChange::ChildrenInvalidated) {
            return;
        }
        if let Some(diff) = diff_filtered_children(old_node, new_node) {
            self.record(visible_parent_id, diff);
        }
    }

    pub(super) fn record_excluded_children_diff(
        &mut self,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
    ) {
        if let Some(parent) = new_node.filtered_parent(&filter_with_root_exception) {
            self.record_children_diff(old_node, new_node, parent.id());
        }
    }

    pub(super) fn record_reparented(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>) {
        let old_parent = old_node
            .filtered_parent(&filter_with_root_exception)
            .map(|p| p.id());
        let new_parent = new_node
            .filtered_parent(&filter_with_root_exception)
            .map(|p| p.id());
        if old_parent != new_parent {
            if let Some(pid) = old_parent {
                self.record(pid, StructureChange::ChildRemoved(old_node.id()));
            }
            if let Some(pid) = new_parent {
                self.record(pid, StructureChange::ChildAdded(new_node.id()));
            }
        }
    }

    pub(super) fn take_events_into(
        &mut self,
        context: &Arc<Context>,
        tree: &A11yTree,
        removed_ids: &FxHashSet<NodeId>,
        out: &mut Vec<QueuedEvent>,
    ) {
        let tree_id = tree.tree_id();
        for parent_id in self.order.drain(..) {
            let Some(change) = self.changed.remove(&parent_id) else {
                continue;
            };
            if removed_ids.contains(&parent_id) || self.newly_included.contains(&parent_id) {
                continue;
            }
            let Some(parent_node) = tree.node_by_id(parent_id) else {
                continue;
            };
            if filter_with_root_exception(&parent_node) != FilterResult::Include {
                continue;
            }
            let (target_id, change_type, runtime_id) = match change {
                StructureChange::ChildAdded(child_id) => {
                    if removed_ids.contains(&child_id)
                        || !tree
                            .node_by_id(child_id)
                            .is_some_and(|c| filter(&c) == FilterResult::Include)
                    {
                        continue;
                    }
                    (
                        child_id,
                        StructureChangeType_ChildAdded,
                        Some(runtime_id_from_node_id(tree_id, child_id)),
                    )
                }
                StructureChange::ChildRemoved(child_id) => (
                    parent_id,
                    StructureChangeType_ChildRemoved,
                    Some(runtime_id_from_node_id(tree_id, child_id)),
                ),
                StructureChange::ChildrenInvalidated => {
                    (parent_id, StructureChangeType_ChildrenInvalidated, None)
                }
            };
            if let Ok(node) = context.get_or_create_platform_node(target_id) {
                out.push(QueuedEvent::StructureChanged {
                    element: node.into_simple(),
                    change_type,
                    runtime_id,
                });
            }
        }
    }
}

#[derive(Default)]
pub(super) struct SelectionChanges {
    pub(super) added_items: FxHashSet<NodeId>,
    pub(super) removed_items: FxHashSet<NodeId>,
}

/// Strictly `'static`, thread-local pooled scratch backing [`super::changes::AdapterChangeHandler`].
///
/// Checked out with `Option::take()` so no `RefCell` borrow is ever held across tree callbacks or
/// Windows UIA COM calls; re-entrant commits safely allocate a temporary scratch.
#[derive(Default)]
pub(super) struct WindowsChangeScratch {
    pub(super) text_changed: FxHashSet<NodeId>,
    pub(super) pending_text_changed: Vec<NodeId>,
    /// Nodes removed in this update; evicted from `Context::platform_nodes` in `finish()` after
    /// all callbacks complete, and suppressed from `pending_text_changed` so removing a child
    /// `TextRun` never recreates a cached `PlatformNode` for an evicted parent text field.
    pub(super) removed_ids: FxHashSet<NodeId>,
    pub(super) structure: StructureTracker,
    /// Ancestors of any `TextRun` / `Label` added, removed, or modified outside pure geometry in
    /// this update, populated before non-`TextRun` updates run so `is_bounds_or_transform_only`
    /// detects descendant text edits (including grandchildren) in O(1).
    pub(super) dirty_text_ancestors: FxHashSet<NodeId>,
    pub(super) selection_changed: FxHashMap<NodeId, SelectionChanges>,
    pub(super) selection_pool: Vec<SelectionChanges>,
}

impl WindowsChangeScratch {
    fn recycle_selection_changes(&mut self) {
        if self.selection_changed.is_empty() {
            return;
        }
        for (_, mut entry) in self.selection_changed.drain() {
            if self.selection_pool.len() < MAX_POOLED_SELECTION_ENTRIES
                && (entry.added_items.capacity() > 0 || entry.removed_items.capacity() > 0)
            {
                entry.added_items.clear();
                entry.removed_items.clear();
                self.selection_pool.push(entry);
            }
        }
    }

    pub(super) fn clear(&mut self) {
        self.text_changed.clear();
        self.pending_text_changed.clear();
        self.removed_ids.clear();
        self.structure.clear();
        self.dirty_text_ancestors.clear();
        self.recycle_selection_changes();
    }

    fn clear_and_cap(&mut self, cap: usize) -> bool {
        self.recycle_selection_changes();
        let pool_cap = cap.min(MAX_POOLED_SELECTION_ENTRIES);
        self.selection_pool.truncate(pool_cap);
        let mut kept = clear_and_cap_set(&mut self.text_changed, cap)
            | clear_and_cap_vec(&mut self.pending_text_changed, cap)
            | clear_and_cap_set(&mut self.removed_ids, cap)
            | self.structure.clear_and_cap(cap)
            | clear_and_cap_set(&mut self.dirty_text_ancestors, cap)
            | clear_and_cap_map(&mut self.selection_changed, cap);
        self.selection_pool.retain_mut(|entry| {
            let entry_kept = clear_and_cap_set(&mut entry.added_items, cap)
                | clear_and_cap_set(&mut entry.removed_items, cap);
            kept |= entry_kept;
            entry_kept > 0
        });
        let pool_target = if self.selection_pool.is_empty() {
            0
        } else {
            pool_cap
        };
        if self.selection_pool.capacity() > pool_target {
            self.selection_pool.shrink_to(pool_target);
            if self.selection_pool.capacity() > pool_target {
                self.selection_pool = Vec::new();
            }
        }
        (kept | self.selection_pool.capacity()) > 0
    }
}

thread_local! {
    pub(super) static WINDOWS_CHANGE_SCRATCH: RefCell<Option<WindowsChangeScratch>> =
        const { RefCell::new(None) };
    pub(super) static WINDOWS_CHANGE_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    pub(super) static WINDOWS_CHANGE_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_parked_change_scratch() -> Option<WindowsChangeScratch> {
    WINDOWS_CHANGE_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

fn park_change_scratch(scratch: WindowsChangeScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    WINDOWS_CHANGE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && WINDOWS_CHANGE_REST_EPOCH
                    .try_with(Cell::get)
                    .unwrap_or(stale)
                    == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_change_scratch() {
    let epoch = WINDOWS_CHANGE_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok();
    let Some(mut scratch) = take_parked_change_scratch() else {
        return;
    };
    if let Some(epoch) = epoch
        && scratch.clear_and_cap(ACTIVE_TRIM_CAP)
    {
        park_change_scratch(scratch, epoch);
    }
}

fn release_change_scratch() {
    WINDOWS_CHANGE_REST_EPOCH
        .try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)))
        .ok();
    drop(take_parked_change_scratch());
}

#[cold]
#[inline(never)]
fn register_change_scratch_hooks() {
    register_thread_trim_hook(trim_change_scratch);
    register_thread_rest_hook(release_change_scratch);
}

/// RAII checkout guard for [`WindowsChangeScratch`]; discards on unwind, contention, or stale
/// rest/trim epoch, and drops unparked buffers strictly outside TLS borrows.
pub(super) struct WindowsChangeScratchGuard {
    scratch: WindowsChangeScratch,
    epoch: Option<u64>,
}

impl WindowsChangeScratchGuard {
    pub(super) fn take() -> Self {
        if !WINDOWS_CHANGE_HOOKS_REGISTERED
            .try_with(|flag| flag.replace(true))
            .unwrap_or(true)
        {
            register_change_scratch_hooks();
        }
        let (mut scratch, epoch) = WINDOWS_CHANGE_SCRATCH
            .try_with(|cell| {
                let Ok(mut slot) = cell.try_borrow_mut() else {
                    return (WindowsChangeScratch::default(), None);
                };
                let scratch = slot.take().unwrap_or_default();
                let epoch = WINDOWS_CHANGE_REST_EPOCH.try_with(Cell::get).ok();
                (scratch, epoch)
            })
            .unwrap_or_else(|_| (WindowsChangeScratch::default(), None));
        scratch.clear();
        Self { scratch, epoch }
    }
}

impl Deref for WindowsChangeScratchGuard {
    type Target = WindowsChangeScratch;
    #[inline]
    fn deref(&self) -> &WindowsChangeScratch {
        &self.scratch
    }
}

impl DerefMut for WindowsChangeScratchGuard {
    #[inline]
    fn deref_mut(&mut self) -> &mut WindowsChangeScratch {
        &mut self.scratch
    }
}

impl Drop for WindowsChangeScratchGuard {
    fn drop(&mut self) {
        let Some(expected_epoch) = self.epoch.take() else {
            return;
        };
        if std::thread::panicking() {
            return;
        }
        let stale = expected_epoch.wrapping_add(1);
        if WINDOWS_CHANGE_REST_EPOCH
            .try_with(Cell::get)
            .unwrap_or(stale)
            != expected_epoch
        {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_RETAINED_CAP) {
            park_change_scratch(scratch, expected_epoch);
        }
    }
}

/// Streaming, zero-allocation classifier comparing two child `NodeId` iterators.
///
/// Stops as soon as neither a single removal nor a single insertion can explain the difference,
/// and never polls either iterator past its first `None`.
pub(super) fn diff_node_id_iters(
    mut oi: impl Iterator<Item = NodeId>,
    mut ni: impl Iterator<Item = NodeId>,
) -> Option<StructureChange> {
    loop {
        match (oi.next(), ni.next()) {
            (Some(a), Some(b)) if a == b => continue,
            (None, None) => return None,
            (Some(a), None) => {
                return Some(if oi.next().is_none() {
                    StructureChange::ChildRemoved(a)
                } else {
                    StructureChange::ChildrenInvalidated
                });
            }
            (None, Some(b)) => {
                return Some(if ni.next().is_none() {
                    StructureChange::ChildAdded(b)
                } else {
                    StructureChange::ChildrenInvalidated
                });
            }
            (Some(a), Some(b)) => {
                let mut prev_o = Some(a);
                let mut prev_n = Some(b);
                let mut maybe_removed = true;
                let mut maybe_added = true;
                loop {
                    let on = if prev_o.is_some() { oi.next() } else { None };
                    let nn = if prev_n.is_some() { ni.next() } else { None };
                    if maybe_removed && on != prev_n {
                        maybe_removed = false;
                    }
                    if maybe_added && nn != prev_o {
                        maybe_added = false;
                    }
                    if !maybe_removed && !maybe_added {
                        return Some(StructureChange::ChildrenInvalidated);
                    }
                    if on.is_none() && nn.is_none() {
                        return Some(if maybe_removed {
                            StructureChange::ChildRemoved(a)
                        } else {
                            StructureChange::ChildAdded(b)
                        });
                    }
                    prev_o = on;
                    prev_n = nn;
                }
            }
        }
    }
}

/// Classifies the difference between `old` and `new`'s included UIA children as unchanged (`None`),
/// a single insertion or removal (preserving relative order of all other children), or a broader
/// change (`ChildrenInvalidated`, covering pure reorders, simultaneous add/remove + reorder,
/// replacements, and multi-child edits).
fn diff_filtered_children(old: &NodeRef<'_>, new: &NodeRef<'_>) -> Option<StructureChange> {
    diff_node_id_iters(
        old.filtered_children(&filter).map(|c| c.id()),
        new.filtered_children(&filter).map(|c| c.id()),
    )
}
