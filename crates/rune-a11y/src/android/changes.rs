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
    is_android_exposed,
};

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
    accessibility_focus: &mut Option<i32>,
    hover_target: &mut Option<i32>,
    tree: &mut A11yTree,
    apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
) {
    let mut handler = AdapterChangeHandler {
        events,
        node_id_map,
        accessibility_focus,
        hover_target,
        enqueued_window_content_changed: false,
        checked_text_change: FxHashSet::default(),
    };
    apply(tree, &mut handler);
    handler.prune_excluded_virtual_view(tree, *handler.accessibility_focus);
    handler.prune_excluded_virtual_view(tree, *handler.hover_target);
}

pub(crate) fn update_tree(
    events: &mut Vec<QueuedEvent>,
    node_id_map: &mut NodeIdMap,
    accessibility_focus: &mut Option<i32>,
    hover_target: &mut Option<i32>,
    tree: &mut A11yTree,
    update: TreeUpdate,
) {
    let mut handler = AdapterChangeHandler {
        events,
        node_id_map,
        accessibility_focus,
        hover_target,
        enqueued_window_content_changed: false,
        checked_text_change: FxHashSet::default(),
    };
    tree.apply_update(update, &mut handler);
    handler.prune_excluded_virtual_view(tree, *handler.accessibility_focus);
    handler.prune_excluded_virtual_view(tree, *handler.hover_target);
}

struct AdapterChangeHandler<'a> {
    events: &'a mut Vec<QueuedEvent>,
    node_id_map: &'a mut NodeIdMap,
    accessibility_focus: &'a mut Option<i32>,
    hover_target: &'a mut Option<i32>,
    enqueued_window_content_changed: bool,
    checked_text_change: FxHashSet<NodeId>,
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

    fn emit_text_change_if_needed_parent(
        &mut self,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
    ) {
        if !self.checked_text_change.insert(new_node.id()) {
            return;
        }
        let old_text = NodeWrapper(old_node).text();
        let new_text = NodeWrapper(new_node).text();
        if old_text != new_text {
            let id = self.node_id_map.get_or_create_java_id(new_node);
            self.events.push(QueuedEvent::TextChanged {
                virtual_view_id: id,
                old: old_text.unwrap_or_default(),
                new: new_text.unwrap_or_default(),
            });
        }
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
        if !node.is_root() {
            self.prune_removed_node(node.id());
        }
        for child in node.children() {
            self.prune_subtree(&child);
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
}

impl BridgeChangeHandler for AdapterChangeHandler<'_> {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.enqueue_window_content_changed_if_needed();
        if filter(node) != FilterResult::Include {
            return;
        }
        if node.live() != Live::Off && NodeWrapper(node).content_description().is_some() {
            self.enqueue_live_region_changed(node);
        }
    }

    fn node_updated(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>, _flags: ChangeFlags) {
        self.enqueue_window_content_changed_if_needed();
        if matches!(new_node.role(), Role::TextRun | Role::GenericContainer)
            && let (Some(old_parent), Some(new_parent)) = (
                old_node.filtered_parent(&filter),
                new_node.filtered_parent(&filter),
            )
            && old_parent.id() == new_parent.id()
        {
            self.emit_text_change_if_needed_parent(&old_parent, &new_parent);
        }
        let new_filter = filter(new_node);
        if new_filter != FilterResult::Include {
            if !new_node.is_root() {
                match new_filter {
                    FilterResult::ExcludeSubtree => self.prune_subtree(new_node),
                    FilterResult::ExcludeNode => self.prune_removed_node(new_node.id()),
                    FilterResult::Include => unreachable!(),
                }
            }
            return;
        }
        let old_wrapper = NodeWrapper(old_node);
        let new_wrapper = NodeWrapper(new_node);
        if let Some(new_desc) = new_wrapper.content_description()
            && new_node.live() != Live::Off
            && (Some(&new_desc) != old_wrapper.content_description().as_ref()
                || new_node.live() != old_node.live()
                || filter(old_node) != FilterResult::Include)
        {
            self.enqueue_live_region_changed(new_node);
        }
        self.emit_text_change_if_needed_parent(old_node, new_node);
        if (old_node.raw_text_selection() != new_node.raw_text_selection()
            || (new_node.has_text_selection() && old_node.is_focused() != new_node.is_focused()))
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

    fn focus_moved(&mut self, _old_node: Option<&NodeRef<'_>>, new_node: Option<&NodeRef<'_>>) {
        if let Some(new_node) = new_node {
            enqueue_focus_event_if_applicable(self.events, self.node_id_map, new_node);
        }
    }

    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.enqueue_window_content_changed_if_needed();
        self.prune_removed_node(node.id());
    }
}