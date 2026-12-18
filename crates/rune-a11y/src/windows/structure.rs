//! Coalesced per-parent UI Automation `StructureChanged` tracking for [`super::changes`].

use std::sync::Arc;

use rune_core::fx::{FxHashMap, FxHashSet};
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
use super::util::QueuedEvent;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StructureChange {
    ChildAdded(NodeId),
    ChildRemoved(NodeId),
    ChildrenInvalidated,
}

#[derive(Default)]
pub(super) struct StructureTracker {
    /// Nodes added or transitioning from excluded to included in this update; suppresses redundant
    /// nested `StructureChanged` events on newly exposed containers.
    newly_included: FxHashSet<NodeId>,
    /// Coalesced per-parent UIA structure changes flushed in `finish()`: one single add/remove
    /// emits `ChildAdded` / `ChildRemoved`; any second change, mixed add+remove, or reorder
    /// collapses into a single `ChildrenInvalidated` on the parent so bulk updates never flood UIA.
    changed: FxHashMap<NodeId, StructureChange>,
    order: Vec<NodeId>,
}

impl StructureTracker {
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

    pub(super) fn take_events(
        &mut self,
        context: &Arc<Context>,
        tree: &A11yTree,
        removed_ids: &FxHashSet<NodeId>,
    ) -> Vec<QueuedEvent> {
        let mut out = Vec::new();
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
        out
    }
}

/// Classifies the difference between `old` and `new`'s included UIA children as unchanged (`None`),
/// a single insertion or removal (preserving relative order of all other children), or a broader
/// change (`ChildrenInvalidated`, covering pure reorders, simultaneous add/remove + reorder,
/// replacements, and multi-child edits).
fn diff_filtered_children(old: &NodeRef<'_>, new: &NodeRef<'_>) -> Option<StructureChange> {
    let mut oi = old.filtered_children(&filter).map(|c| c.id());
    let mut ni = new.filtered_children(&filter).map(|c| c.id());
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
                let o_rest: Vec<NodeId> = oi.collect();
                let n_rest: Vec<NodeId> = ni.collect();
                let is_removed = o_rest.first() == Some(&b) && o_rest[1..] == n_rest[..];
                let is_added = n_rest.first() == Some(&a) && n_rest[1..] == o_rest[..];
                return Some(if is_removed {
                    StructureChange::ChildRemoved(a)
                } else if is_added {
                    StructureChange::ChildAdded(b)
                } else {
                    StructureChange::ChildrenInvalidated
                });
            }
        }
    }
}
