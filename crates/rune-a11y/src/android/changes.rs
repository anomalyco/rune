//! Tree change observer translating [`crate::A11yTree`] deltas into queued Android events
//! and pruning removed nodes from [`NodeIdMap`].

#![forbid(unsafe_code)]

use rune_core::fx::FxHashSet;

use crate::filter::FilterResult;
use crate::model::{NodeId, TreeUpdate};
use crate::roles::{Live, Role};
use crate::tree::{A11yTree, BridgeChangeHandler, ChangeFlags, NodeRef};

use super::event::{QueuedEvent, ScrollDimension};
use super::node::NodeWrapper;
use super::util::{
    EVENT_VIEW_ACCESSIBILITY_FOCUS_CLEARED, EVENT_VIEW_FOCUSED, EVENT_VIEW_HOVER_EXIT,
    EVENT_VIEW_SCROLLED, EVENT_VIEW_SELECTED, HOST_VIEW_ID, NodeIdMap, android_filter as filter,
    android_filter_local, android_filter_with_hidden, android_filtered_parent, is_android_exposed,
};

const SCRATCH_RETAIN_CAP: usize = 1024;
const OWN_TEXT_FLAGS: ChangeFlags = ChangeFlags::TEXT_OR_VALUE
    .union(ChangeFlags::CHILDREN)
    .union(ChangeFlags::ROLE_OR_FLAGS)
    .union(ChangeFlags::TEXT_RUN);
const TEXT_RUN_CHANGE_FLAGS: ChangeFlags = ChangeFlags::TEXT_OR_VALUE
    .union(ChangeFlags::TEXT_RUN)
    .union(ChangeFlags::ROLE_OR_FLAGS);

#[inline]
const fn has_any(flags: ChangeFlags, mask: ChangeFlags) -> bool {
    (flags.0 & mask.0) != 0
}

#[inline]
fn is_text_barrier(node: &NodeRef<'_>) -> bool {
    node.is_text_input()
        || matches!(
            node.role(),
            Role::Document | Role::RootWebArea | Role::Terminal
        )
}

#[inline]
fn always_has_text_ranges(node: &NodeRef<'_>) -> bool {
    matches!(node.role(), Role::Document | Role::RootWebArea)
}

#[inline]
fn can_have_text_ranges(node: &NodeRef<'_>) -> bool {
    always_has_text_ranges(node)
        || node.is_text_input()
        || matches!(node.role(), Role::Label | Role::Terminal)
}

#[inline]
fn may_emit_parent_text(node: &NodeRef<'_>) -> bool {
    if node.label_comes_from_value() {
        true
    } else if node.raw_value().is_some() {
        node.is_password_input()
    } else {
        can_have_text_ranges(node)
    }
}

#[inline]
fn first_local_included_parent<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut cur = node.parent();
    while let Some(anc) = cur {
        match android_filter_local(&anc) {
            FilterResult::Include => return Some(anc),
            FilterResult::ExcludeNode => cur = anc.parent(),
            FilterResult::ExcludeSubtree => return None,
        }
    }
    None
}

#[inline]
fn direct_content_description<'a>(node: &NodeRef<'a>) -> Option<&'a str> {
    if node.label_comes_from_value() {
        node.raw_value()
    } else {
        node.data().label()
    }
}

fn live_content_description_changed(
    old_node: &NodeRef<'_>,
    new_node: &NodeRef<'_>,
    flags: ChangeFlags,
    live_or_vis_changed: bool,
) -> bool {
    let new_direct = direct_content_description(new_node);
    if live_or_vis_changed {
        return new_direct.is_some() || NodeWrapper(new_node).content_description().is_some();
    }
    if let Some(new_str) = new_direct {
        if let Some(old_str) = direct_content_description(old_node) {
            let source_flipped =
                old_node.label_comes_from_value() != new_node.label_comes_from_value();
            return (has_any(flags, ChangeFlags::TEXT_OR_VALUE) || source_flipped)
                && old_str != new_str;
        }
        return NodeWrapper(old_node).content_description().as_deref() != Some(new_str);
    }
    NodeWrapper(new_node)
        .content_description()
        .is_some_and(|new_desc| {
            Some(&new_desc) != NodeWrapper(old_node).content_description().as_ref()
        })
}

fn clear_capped(set: &mut FxHashSet<NodeId>) {
    set.clear();
    if set.capacity() > SCRATCH_RETAIN_CAP {
        set.shrink_to_fit();
    }
}

/// Reusable per-adapter scratch sets for [`AdapterChangeHandler`], avoiding per-update heap
/// allocations while capping retained capacity after transient spikes.
#[derive(Debug, Default)]
pub(crate) struct ChangeScratch {
    checked_text_change: FxHashSet<NodeId>,
    dirty_text_ancestors: FxHashSet<NodeId>,
    skipped_text_containers: FxHashSet<NodeId>,
    skipped_wrapper_parents: FxHashSet<NodeId>,
    pruned_subtrees: FxHashSet<NodeId>,
}

impl ChangeScratch {
    fn clear(&mut self) {
        clear_capped(&mut self.checked_text_change);
        clear_capped(&mut self.dirty_text_ancestors);
        clear_capped(&mut self.skipped_text_containers);
        clear_capped(&mut self.skipped_wrapper_parents);
        clear_capped(&mut self.pruned_subtrees);
    }
}

pub(crate) fn enqueue_window_content_changed(events: &mut Vec<QueuedEvent>) {
    events.push(QueuedEvent::WindowContentChanged {
        virtual_view_id: HOST_VIEW_ID,
    });
}

pub(crate) fn enqueue_focus_event_if_applicable(
    events: &mut Vec<QueuedEvent>,
    node_id_map: &mut NodeIdMap,
    node: &NodeRef<'_>,
) {
    if !is_android_exposed(node) || (node.is_root() && node.role() == Role::Window) {
        return;
    }
    let id = node_id_map.get_or_create_java_id(node);
    events.push(QueuedEvent::Simple {
        virtual_view_id: id,
        event_type: EVENT_VIEW_FOCUSED,
    });
}

pub(crate) fn with_change_handler(
    events: &mut Vec<QueuedEvent>,
    node_id_map: &mut NodeIdMap,
    scratch: &mut ChangeScratch,
    accessibility_focus: &mut Option<i32>,
    hover_target: &mut Option<i32>,
    tree: &mut A11yTree,
    apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
) {
    scratch.clear();
    let mut handler = AdapterChangeHandler {
        events,
        node_id_map,
        scratch,
        accessibility_focus,
        hover_target,
        enqueued_window_content_changed: false,
        any_text_runs: tree.has_text_runs(),
        prune_steps: 0,
        sweep_mapped_on_finish: false,
    };
    apply(tree, &mut handler);
    handler.finish(tree);
}

pub(crate) fn update_tree(
    events: &mut Vec<QueuedEvent>,
    node_id_map: &mut NodeIdMap,
    scratch: &mut ChangeScratch,
    accessibility_focus: &mut Option<i32>,
    hover_target: &mut Option<i32>,
    tree: &mut A11yTree,
    update: TreeUpdate,
) {
    let mut update = Some(update);
    with_change_handler(
        events,
        node_id_map,
        scratch,
        accessibility_focus,
        hover_target,
        tree,
        &mut |tree, handler| {
            if let Some(update) = update.take() {
                tree.apply_update(update, handler);
            }
        },
    );
}

struct AdapterChangeHandler<'a> {
    events: &'a mut Vec<QueuedEvent>,
    node_id_map: &'a mut NodeIdMap,
    scratch: &'a mut ChangeScratch,
    accessibility_focus: &'a mut Option<i32>,
    hover_target: &'a mut Option<i32>,
    enqueued_window_content_changed: bool,
    any_text_runs: bool,
    prune_steps: usize,
    sweep_mapped_on_finish: bool,
}

impl Drop for AdapterChangeHandler<'_> {
    fn drop(&mut self) {
        self.scratch.clear();
    }
}

impl AdapterChangeHandler<'_> {
    fn enqueue_window_content_changed_if_needed(&mut self) {
        if self.enqueued_window_content_changed {
            return;
        }
        enqueue_window_content_changed(self.events);
        self.enqueued_window_content_changed = true;
    }

    fn enqueue_live_region_changed(&mut self, node: &NodeRef<'_>) {
        let id = self.node_id_map.get_or_create_java_id(node);
        self.events.push(QueuedEvent::WindowContentChanged {
            virtual_view_id: id,
        });
    }

    fn mark_dirty_text_ancestors(&mut self, node: &NodeRef<'_>) {
        let mut cur = node.parent();
        while let Some(anc) = cur {
            let inserted = self.scratch.dirty_text_ancestors.insert(anc.id());
            if is_text_barrier(&anc) || !inserted {
                break;
            }
            cur = anc.parent();
        }
    }

    fn mark_and_flush_text_ancestors(
        &mut self,
        start: &NodeRef<'_>,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
        stop_if_seen: bool,
    ) {
        let mut cur = start.parent();
        while let Some(anc) = cur {
            let anc_id = anc.id();
            let inserted = self.scratch.dirty_text_ancestors.insert(anc_id);
            if self.scratch.skipped_text_containers.remove(&anc_id) {
                self.scratch.skipped_wrapper_parents.remove(&anc_id);
                if let (Some(old_anc), Some(new_anc)) = (
                    old_node.tree.node_by_id(anc_id),
                    new_node.tree.node_by_id(anc_id),
                ) {
                    self.emit_text_change_if_needed_parent(&old_anc, &new_anc);
                }
            } else if self.scratch.skipped_wrapper_parents.remove(&anc_id)
                && let (Some(old_anc), Some(new_anc)) = (
                    old_node.tree.node_by_id(anc_id),
                    new_node.tree.node_by_id(anc_id),
                )
                && filter(&old_anc) == FilterResult::Include
                && filter(&new_anc) == FilterResult::Include
            {
                self.emit_text_change_if_needed_parent(&old_anc, &new_anc);
            }
            if is_text_barrier(&anc)
                || (stop_if_seen
                    && !inserted
                    && self.scratch.skipped_text_containers.is_empty()
                    && self.scratch.skipped_wrapper_parents.is_empty())
            {
                break;
            }
            cur = anc.parent();
        }
    }

    fn node_text(&self, node: &NodeRef<'_>) -> Option<String> {
        if !node.label_comes_from_value() && node.raw_value().is_some() {
            return node.value();
        }
        if !self.any_text_runs {
            return always_has_text_ranges(node).then(String::new);
        }
        if !always_has_text_ranges(node)
            && (!can_have_text_ranges(node) || node.data().children().is_empty())
        {
            return None;
        }
        node.supports_text_ranges()
            .then(|| node.document_range().text())
    }

    fn push_text_changed(&mut self, new_node: &NodeRef<'_>, old: String, new: String) {
        let id = self.node_id_map.get_or_create_java_id(new_node);
        self.events.push(QueuedEvent::TextChanged {
            virtual_view_id: id,
            old,
            new,
        });
    }

    fn emit_text_change_if_needed_parent(
        &mut self,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
    ) {
        let old_raw = old_node.raw_value();
        let new_raw = new_node.raw_value();
        if old_raw.is_none()
            && new_raw.is_none()
            && !can_have_text_ranges(old_node)
            && !can_have_text_ranges(new_node)
        {
            return;
        }
        if !self.scratch.checked_text_change.insert(new_node.id()) {
            return;
        }
        if !old_node.label_comes_from_value()
            && !new_node.label_comes_from_value()
            && let (Some(old_val), Some(new_val)) = (old_raw, new_raw)
            && !old_node.is_password_input()
            && !new_node.is_password_input()
        {
            if old_val != new_val {
                self.push_text_changed(new_node, old_val.to_owned(), new_val.to_owned());
            }
            return;
        }
        if !self.any_text_runs
            && old_raw.is_none()
            && new_raw.is_none()
            && always_has_text_ranges(old_node) == always_has_text_ranges(new_node)
        {
            return;
        }
        let old_text = self.node_text(old_node);
        let new_text = self.node_text(new_node);
        if old_text != new_text {
            self.push_text_changed(
                new_node,
                old_text.unwrap_or_default(),
                new_text.unwrap_or_default(),
            );
        }
    }

    fn emit_text_change_if_needed_node(
        &mut self,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
        flags: ChangeFlags,
    ) {
        let old_raw = old_node.raw_value();
        let new_raw = new_node.raw_value();
        let may_range = can_have_text_ranges(old_node) || can_have_text_ranges(new_node);
        if old_raw.is_none() && new_raw.is_none() && !may_range {
            return;
        }
        let id = new_node.id();
        if self.scratch.checked_text_change.contains(&id) {
            return;
        }
        let has_children =
            !old_node.data().children().is_empty() || !new_node.data().children().is_empty();
        if !old_node.label_comes_from_value()
            && !new_node.label_comes_from_value()
            && let (Some(old_val), Some(new_val)) = (old_raw, new_raw)
        {
            if !old_node.is_password_input() && !new_node.is_password_input() {
                if !has_any(flags, ChangeFlags::TEXT_OR_VALUE) {
                    return;
                }
                self.scratch.checked_text_change.insert(id);
                if old_val != new_val {
                    self.push_text_changed(new_node, old_val.to_owned(), new_val.to_owned());
                }
                return;
            }
            if !has_any(flags, OWN_TEXT_FLAGS) && !self.scratch.dirty_text_ancestors.contains(&id) {
                if self.any_text_runs && has_children {
                    self.scratch.skipped_text_containers.insert(id);
                }
                return;
            }
        } else if !has_any(flags, OWN_TEXT_FLAGS)
            && !self.scratch.dirty_text_ancestors.contains(&id)
        {
            if self.any_text_runs && may_range && has_children {
                self.scratch.skipped_text_containers.insert(id);
            }
            return;
        }
        self.emit_text_change_if_needed_parent(old_node, new_node);
    }

    fn clear_tracked_virtual_view(&mut self, removed_id: i32) {
        if *self.accessibility_focus == Some(removed_id) {
            *self.accessibility_focus = None;
            self.events.push(QueuedEvent::InvalidateHost);
            self.events.push(QueuedEvent::Simple {
                virtual_view_id: removed_id,
                event_type: EVENT_VIEW_ACCESSIBILITY_FOCUS_CLEARED,
            });
        }
        if *self.hover_target == Some(removed_id) {
            *self.hover_target = None;
            self.events.push(QueuedEvent::Simple {
                virtual_view_id: removed_id,
                event_type: EVENT_VIEW_HOVER_EXIT,
            });
        }
    }

    fn prune_removed_node(&mut self, node_id: NodeId) {
        if let Some(removed_id) = self.node_id_map.remove(node_id) {
            self.clear_tracked_virtual_view(removed_id);
        }
    }

    fn prune_subtree(&mut self, node: &NodeRef<'_>) {
        if self.node_id_map.is_empty() || self.sweep_mapped_on_finish {
            return;
        }
        let has_children = !node.data().children().is_empty();
        if has_children && !self.scratch.pruned_subtrees.insert(node.id()) {
            return;
        }
        if !node.is_root() {
            self.prune_removed_node(node.id());
        }
        if !has_children || self.node_id_map.is_empty() {
            return;
        }
        for child in node.children() {
            self.prune_steps += 1;
            if self.prune_steps > self.node_id_map.len() {
                self.sweep_mapped_on_finish = true;
                return;
            }
            self.prune_subtree(&child);
            if self.node_id_map.is_empty() || self.sweep_mapped_on_finish {
                return;
            }
        }
    }

    fn prune_excluded_virtual_view(&mut self, tree: &A11yTree, virtual_view_id: Option<i32>) {
        let Some(virtual_view_id) = virtual_view_id.filter(|&id| id != HOST_VIEW_ID) else {
            return;
        };
        let Some(node_id) = self.node_id_map.get(virtual_view_id) else {
            self.clear_tracked_virtual_view(virtual_view_id);
            return;
        };
        let excluded = match tree.node_by_id(node_id) {
            Some(node) => !is_android_exposed(&node),
            None => true,
        };
        if excluded {
            self.prune_removed_node(node_id);
        }
    }

    fn finish(&mut self, tree: &A11yTree) {
        self.prune_excluded_virtual_view(tree, *self.accessibility_focus);
        self.prune_excluded_virtual_view(tree, *self.hover_target);
        if self.sweep_mapped_on_finish && !self.node_id_map.is_empty() {
            self.node_id_map.retain_nodes(|node_id| {
                tree.node_by_id(node_id)
                    .is_some_and(|node| is_android_exposed(&node))
            });
        }
    }

    fn propagate_descendant_text_changes(
        &mut self,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
        flags: ChangeFlags,
    ) {
        let old_role = old_node.role();
        let new_role = new_node.role();
        if new_role == Role::TextRun {
            self.any_text_runs = true;
        }
        if !self.any_text_runs {
            return;
        }
        let parent_changed = has_any(flags, ChangeFlags::RELATIONS_OR_META)
            && old_node.parent_id() != new_node.parent_id();
        let barrier_changed = has_any(flags, ChangeFlags::ROLE_OR_FLAGS)
            && is_text_barrier(old_node) != is_text_barrier(new_node);
        let text_run_changed = (old_role == Role::TextRun || new_role == Role::TextRun)
            && (has_any(flags, TEXT_RUN_CHANGE_FLAGS) || parent_changed);
        let container_mutated = (!is_text_barrier(new_node) || !is_text_barrier(old_node))
            && (has_any(flags, ChangeFlags::CHILDREN)
                || (parent_changed
                    && (!old_node.data().children().is_empty()
                        || !new_node.data().children().is_empty())));
        if text_run_changed || barrier_changed || container_mutated {
            if parent_changed {
                self.mark_and_flush_text_ancestors(old_node, old_node, new_node, false);
            }
            let stop_if_seen = text_run_changed && !parent_changed;
            self.mark_and_flush_text_ancestors(new_node, old_node, new_node, stop_if_seen);
        }
        let propagate_parent = match new_role {
            Role::TextRun => has_any(flags, TEXT_RUN_CHANGE_FLAGS) || parent_changed,
            Role::GenericContainer => has_any(flags, OWN_TEXT_FLAGS) || parent_changed,
            _ => false,
        };
        if propagate_parent {
            if let (Some(old_parent), Some(new_parent)) = (
                android_filtered_parent(old_node),
                android_filtered_parent(new_node),
            ) && old_parent.id() == new_parent.id()
            {
                self.emit_text_change_if_needed_parent(&old_parent, &new_parent);
            }
        } else if matches!(new_role, Role::TextRun | Role::GenericContainer)
            && let Some(new_cand) = first_local_included_parent(new_node)
            && may_emit_parent_text(&new_cand)
        {
            let cand_id = new_cand.id();
            if self.scratch.checked_text_change.contains(&cand_id)
                || self.scratch.skipped_text_containers.contains(&cand_id)
                || self.scratch.skipped_wrapper_parents.contains(&cand_id)
            {
                return;
            }
            if let Some(old_cand) = first_local_included_parent(old_node)
                && old_cand.id() == cand_id
            {
                if self.scratch.dirty_text_ancestors.contains(&cand_id) {
                    if filter(&old_cand) == FilterResult::Include
                        && filter(&new_cand) == FilterResult::Include
                    {
                        self.emit_text_change_if_needed_parent(&old_cand, &new_cand);
                    }
                } else {
                    self.scratch.skipped_wrapper_parents.insert(cand_id);
                }
            }
        }
    }

    fn is_included_or_prune(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>) -> bool {
        let skip_prune = self.node_id_map.is_empty() || self.sweep_mapped_on_finish;
        let local_filter = android_filter_local(new_node);
        if local_filter != FilterResult::Include {
            if !skip_prune {
                match local_filter {
                    FilterResult::ExcludeSubtree => {
                        // Also prune descendants when the root itself transitions to hidden
                        // (`prune_subtree` preserves the root's own entry if present).
                        if !old_node.is_hidden() {
                            self.prune_subtree(new_node);
                        }
                    }
                    FilterResult::ExcludeNode if !new_node.is_root() => {
                        if new_node.data().children().is_empty() {
                            self.prune_removed_node(new_node.id());
                        } else {
                            let (new_filter, new_hidden) = android_filter_with_hidden(new_node);
                            match new_filter {
                                FilterResult::ExcludeSubtree => {
                                    if !(new_hidden && old_node.is_hidden()) {
                                        self.prune_subtree(new_node);
                                    }
                                }
                                FilterResult::ExcludeNode => {
                                    self.prune_removed_node(new_node.id());
                                }
                                FilterResult::Include => unreachable!(),
                            }
                        }
                    }
                    FilterResult::ExcludeNode | FilterResult::Include => {}
                }
            }
            return false;
        }
        if skip_prune {
            return filter(new_node) == FilterResult::Include;
        }
        let (new_filter, new_hidden) = android_filter_with_hidden(new_node);
        if new_filter != FilterResult::Include {
            // `local_filter == Include` implies `new_filter` can only be `ExcludeSubtree`.
            if !new_node.is_root() && !(new_hidden && old_node.is_hidden()) {
                self.prune_subtree(new_node);
            }
            return false;
        }
        true
    }
}

impl BridgeChangeHandler for AdapterChangeHandler<'_> {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.enqueue_window_content_changed_if_needed();
        if node.role() == Role::TextRun {
            self.any_text_runs = true;
            self.mark_dirty_text_ancestors(node);
        }
        if node.live() != Live::Off
            && filter(node) == FilterResult::Include
            && (direct_content_description(node).is_some()
                || NodeWrapper(node).content_description().is_some())
        {
            self.enqueue_live_region_changed(node);
        }
    }

    fn node_updated(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>, flags: ChangeFlags) {
        self.enqueue_window_content_changed_if_needed();
        self.propagate_descendant_text_changes(old_node, new_node, flags);
        if !self.is_included_or_prune(old_node, new_node) {
            return;
        }
        let new_live = new_node.live();
        if new_live != Live::Off
            && live_content_description_changed(
                old_node,
                new_node,
                flags,
                new_live != old_node.live() || filter(old_node) != FilterResult::Include,
            )
        {
            self.enqueue_live_region_changed(new_node);
        }
        self.emit_text_change_if_needed_node(old_node, new_node, flags);
        let new_wrapper = NodeWrapper(new_node);
        if new_node.has_text_selection()
            && (old_node.raw_text_selection() != new_node.raw_text_selection()
                || old_node.is_focused() != new_node.is_focused())
            && let Some((start, end)) = new_wrapper.text_selection()
            && let Some(text) = new_wrapper.text()
        {
            let id = self.node_id_map.get_or_create_java_id(new_node);
            self.events.push(QueuedEvent::TextSelectionChanged {
                virtual_view_id: id,
                text,
                start: start.min(i32::MAX as usize) as i32,
                end: end.min(i32::MAX as usize) as i32,
            });
        }
        if has_any(flags, ChangeFlags::NUMERIC_OR_SCROLL) {
            let old_wrapper = NodeWrapper(old_node);
            let scroll_x = old_wrapper
                .scroll_x()
                .zip(new_wrapper.scroll_x())
                .and_then(|(old, new)| {
                    (new != old).then(|| ScrollDimension {
                        current: new,
                        delta: new.saturating_sub(old),
                        max: new_wrapper.max_scroll_x(),
                    })
                });
            let scroll_y = old_wrapper
                .scroll_y()
                .zip(new_wrapper.scroll_y())
                .and_then(|(old, new)| {
                    (new != old).then(|| ScrollDimension {
                        current: new,
                        delta: new.saturating_sub(old),
                        max: new_wrapper.max_scroll_y(),
                    })
                });
            if scroll_x.is_some() || scroll_y.is_some() {
                let id = self.node_id_map.get_or_create_java_id(new_node);
                self.events.push(QueuedEvent::Scrolled {
                    virtual_view_id: id,
                    x: scroll_x,
                    y: scroll_y,
                });
            }
            if let Some(range) = new_wrapper.range()
                && old_node.numeric_value() != Some(range.current)
            {
                let id = self.node_id_map.get_or_create_java_id(new_node);
                let event_type = if *self.accessibility_focus == Some(id) {
                    EVENT_VIEW_SELECTED
                } else {
                    EVENT_VIEW_SCROLLED
                };
                self.events.push(QueuedEvent::RangeValueChanged {
                    virtual_view_id: id,
                    event_type,
                    range,
                });
            }
        }
    }

    fn focus_moved(&mut self, _old_node: Option<&NodeRef<'_>>, new_node: Option<&NodeRef<'_>>) {
        if let Some(new_node) = new_node {
            enqueue_focus_event_if_applicable(self.events, self.node_id_map, new_node);
        }
    }

    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.enqueue_window_content_changed_if_needed();
        if self.any_text_runs
            && (node.role() == Role::TextRun
                || (!is_text_barrier(node) && !node.data().children().is_empty()))
        {
            self.mark_dirty_text_ancestors(node);
        }
        if !self.node_id_map.is_empty() {
            self.prune_removed_node(node.id());
        }
    }
}
