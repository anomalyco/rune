//! Linux AT-SPI2 [`BridgeChangeHandler`] converting [`crate::A11yTree`] diffs into D-Bus signals
//! and interface registration messages.

use std::collections::HashSet;

use rune_core::fx::FxHashSet;

use crate::filter::{FilterResult, VisibleClip, common_filter as filter, visible_clip_rect};
use crate::model::NodeId;
use crate::roles::Role;
use crate::tree::{BridgeChangeHandler, ChangeFlags, NodeRef, TreeView};

use super::adapter::{TreeAdapter, node_selection_state, node_text};
use super::wire::{InterfaceSet, ObjectEvent, Politeness, State};
use super::wrapper::NodeWrapper;

fn is_included_in(tree: TreeView<'_>, id: NodeId) -> bool {
    tree.node_by_id(id)
        .is_some_and(|node| filter(&node) == FilterResult::Include)
}

fn selection_container_id(node: &NodeRef<'_>) -> Option<NodeId> {
    if !node.is_item_like() {
        return None;
    }
    let c = node.selection_container(&filter)?;
    c.is_container_with_selectable_children().then_some(c.id())
}

fn is_popup_role(role: Role) -> bool {
    matches!(
        role,
        Role::Menu | Role::Dialog | Role::AlertDialog | Role::Tooltip | Role::Alert
    )
}

fn is_showing_popup_node(node: &NodeRef<'_>) -> bool {
    if matches!(visible_clip_rect(node), VisibleClip::Hidden) {
        return false;
    }
    let mut cur = Some(*node);
    while let Some(n) = cur {
        if !n.is_root() && is_popup_role(n.role()) {
            return true;
        }
        cur = n.parent();
    }
    false
}

pub(super) struct AdapterChangeHandler<'a> {
    adapter: &'a TreeAdapter,
    added_nodes: HashSet<NodeId>,
    removed_nodes: HashSet<NodeId>,
    deferred_removals: Vec<(NodeId, InterfaceSet, Option<NodeId>, bool)>,
    pending_showing: Vec<NodeId>,
    checked_text_change: FxHashSet<NodeId>,
    selection_changed: FxHashSet<NodeId>,
    hypertext: super::hypertext::HypertextTracker,
}

impl<'a> AdapterChangeHandler<'a> {
    pub(super) fn new(adapter: &'a TreeAdapter) -> Self {
        Self {
            adapter,
            added_nodes: HashSet::new(),
            removed_nodes: HashSet::new(),
            deferred_removals: Vec::new(),
            pending_showing: Vec::new(),
            checked_text_change: FxHashSet::default(),
            selection_changed: FxHashSet::default(),
            hypertext: super::hypertext::HypertextTracker::default(),
        }
    }

    fn add_node(&mut self, node: &NodeRef<'_>) {
        let id = node.id();
        if !self.added_nodes.insert(id) {
            return;
        }
        let wrapper = NodeWrapper(node);
        self.adapter.register_interfaces(id, wrapper.interfaces());
        self.adapter.emit_cache_added(id);
        if node.is_root() && node.role() == Role::Window {
            let idx = self
                .adapter
                .context
                .read_app_context()
                .adapter_index(self.adapter.id)
                .unwrap();
            self.adapter.window_created(idx, id);
        }
        let live = wrapper.live();
        if live != Politeness::None
            && let Some(name) = wrapper.name()
        {
            self.adapter
                .emit_object_event(id, ObjectEvent::Announcement(name, live));
        }
        if is_showing_popup_node(node) {
            self.pending_showing.push(id);
        }
        if node.is_selected() == Some(true) {
            self.enqueue_selection_changed_if_needed(node);
        }
    }

    fn add_subtree(&mut self, node: &NodeRef<'_>) {
        self.add_node(node);
        for child in node.filtered_children(&filter) {
            self.add_subtree(&child);
        }
    }

    fn emit_removed(
        &mut self,
        id: NodeId,
        interfaces: InterfaceSet,
        is_window_root: bool,
        was_popup_showing: bool,
    ) -> bool {
        if !self.removed_nodes.insert(id) {
            return false;
        }
        if is_window_root {
            self.adapter.window_destroyed(id);
        }
        if was_popup_showing {
            self.adapter
                .emit_object_event(id, ObjectEvent::StateChanged(State::Showing, false));
        }
        self.adapter
            .emit_object_event(id, ObjectEvent::StateChanged(State::Defunct, true));
        self.adapter.emit_cache_removed(id);
        self.adapter.unregister_interfaces(id, interfaces);
        true
    }

    fn remove_node(&mut self, node: &NodeRef<'_>) {
        let is_win = node.is_root() && node.role() == Role::Window;
        let was_popup_showing = is_showing_popup_node(node);
        if self.emit_removed(
            node.id(),
            NodeWrapper(node).interfaces(),
            is_win,
            was_popup_showing,
        ) && node.is_selected() == Some(true)
        {
            self.enqueue_selection_changed_if_needed(node);
        }
    }

    fn remove_subtree(&mut self, root: &NodeRef<'_>, new_tree: TreeView<'_>, defer: bool) {
        let mut stack = vec![(*root, false)];
        while let Some((node, visited)) = stack.pop() {
            if !visited {
                stack.push((node, true));
                stack.extend(node.filtered_children(&filter).rev().map(|c| (c, false)));
                continue;
            }
            let id = node.id();
            if is_included_in(new_tree, id) || self.removed_nodes.contains(&id) {
                continue;
            }
            if defer {
                let container = if node.is_selected() == Some(true) {
                    selection_container_id(&node)
                } else {
                    None
                };
                self.deferred_removals.push((
                    id,
                    NodeWrapper(&node).interfaces(),
                    container,
                    is_showing_popup_node(&node),
                ));
            } else {
                self.remove_node(&node);
            }
        }
    }

    fn emit_text_change_if_needed_parent(
        &mut self,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
    ) {
        let id = new_node.id();
        if self.checked_text_change.contains(&id)
            || (!NodeWrapper(old_node).supports_text() && !NodeWrapper(new_node).supports_text())
        {
            return;
        }
        let (Some(old_text), Some(new_text)) = (node_text(old_node), node_text(new_node)) else {
            return;
        };
        self.checked_text_change.insert(id);
        if old_text.as_ref() == new_text.as_ref() {
            return;
        }

        let (mut old_chars, mut new_chars) = (old_text.chars(), new_text.chars());
        let (mut prefix_usv_count, mut prefix_byte_count) = (0i32, 0usize);
        loop {
            match (old_chars.next(), new_chars.next()) {
                (Some(a), Some(b)) if a == b => {
                    prefix_usv_count += 1;
                    prefix_byte_count += b.len_utf8();
                }
                (None, None) => return,
                _ => break,
            }
        }
        let suffix_byte_count = old_text[prefix_byte_count..]
            .chars()
            .rev()
            .zip(new_text[prefix_byte_count..].chars().rev())
            .take_while(|(a, b)| a == b)
            .fold(0usize, |n, (c, _)| n + c.len_utf8());

        let old_content = &old_text[prefix_byte_count..old_text.len() - suffix_byte_count];
        if let Ok(length) = i32::try_from(old_content.chars().count())
            && length > 0
        {
            self.adapter.emit_object_event(
                id,
                ObjectEvent::TextRemoved {
                    start_index: prefix_usv_count,
                    length,
                    content: old_content.to_string(),
                },
            );
        }
        let new_content = &new_text[prefix_byte_count..new_text.len() - suffix_byte_count];
        if let Ok(length) = i32::try_from(new_content.chars().count())
            && length > 0
        {
            self.adapter.emit_object_event(
                id,
                ObjectEvent::TextInserted {
                    start_index: prefix_usv_count,
                    length,
                    content: new_content.to_string(),
                },
            );
        }
    }

    fn emit_text_change_if_needed(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>) {
        if matches!(new_node.role(), Role::TextRun | Role::GenericContainer) {
            if let (Some(old_p), Some(new_p)) = (
                old_node.filtered_parent(&filter),
                new_node.filtered_parent(&filter),
            ) {
                self.emit_text_change_if_needed_parent(&old_p, &new_p);
            }
        } else {
            self.emit_text_change_if_needed_parent(old_node, new_node);
        }
    }

    fn emit_text_selection_change(&self, old_node: Option<&NodeRef<'_>>, new_node: &NodeRef<'_>) {
        let Some((new_span, new_focus)) = node_selection_state(new_node) else {
            return;
        };
        let Some(old_node) = old_node else {
            if new_span.is_some() {
                self.adapter
                    .emit_object_event(new_node.id(), ObjectEvent::TextSelectionChanged);
            }
            if let Some(offset) = new_focus.and_then(|o| i32::try_from(o).ok()) {
                self.adapter
                    .emit_object_event(new_node.id(), ObjectEvent::CaretMoved(offset));
            }
            return;
        };
        if !old_node.is_focused() {
            return;
        }
        let same_kind = new_node.supports_text_ranges() == old_node.supports_text_ranges();
        if same_kind
            && new_node.raw_text_selection() == old_node.raw_text_selection()
            && (new_node.supports_text_ranges() || old_node.raw_value() == new_node.raw_value())
        {
            return;
        }
        let (old_span, old_focus) = node_selection_state(old_node).unwrap_or((None, None));
        if new_node.raw_text_selection().is_some()
            && (new_span != old_span || (new_span.is_some() && old_focus != new_focus))
        {
            self.adapter
                .emit_object_event(new_node.id(), ObjectEvent::TextSelectionChanged);
        }
        if old_focus != new_focus
            && let Some(offset) = new_focus.and_then(|o| i32::try_from(o).ok())
        {
            self.adapter
                .emit_object_event(new_node.id(), ObjectEvent::CaretMoved(offset));
        }
    }

    fn enqueue_selection_changed_if_needed(&mut self, node: &NodeRef<'_>) {
        if let Some(id) = selection_container_id(node) {
            self.selection_changed.insert(id);
        }
    }

    pub(super) fn finish(&mut self) {
        for (id, interfaces, container, was_popup_showing) in
            core::mem::take(&mut self.deferred_removals)
        {
            if self.emit_removed(id, interfaces, false, was_popup_showing)
                && let Some(c) = container
            {
                self.selection_changed.insert(c);
            }
        }
        self.hypertext.reconcile(
            &self.added_nodes,
            &self.removed_nodes,
            |id, iface| self.adapter.register_interfaces(id, iface),
            |id, iface| self.adapter.unregister_interfaces(id, iface),
        );
        for id in core::mem::take(&mut self.pending_showing) {
            if !self.removed_nodes.contains(&id) {
                self.adapter
                    .emit_object_event(id, ObjectEvent::StateChanged(State::Showing, true));
            }
        }
        for &id in &self.selection_changed {
            if !self.removed_nodes.contains(&id) {
                self.adapter
                    .emit_object_event(id, ObjectEvent::SelectionChanged);
            }
        }
    }
}

impl BridgeChangeHandler for AdapterChangeHandler<'_> {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.hypertext.record_new(node);
        if filter(node) == FilterResult::Include {
            self.add_node(node);
        }
    }

    fn node_updated(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>, _flags: ChangeFlags) {
        self.hypertext.record_old(old_node);
        self.hypertext.record_new(new_node);
        self.emit_text_change_if_needed(old_node, new_node);
        match (filter(old_node), filter(new_node)) {
            (FilterResult::ExcludeSubtree, FilterResult::Include) => self.add_subtree(new_node),
            (FilterResult::ExcludeNode, FilterResult::Include) => self.add_node(new_node),
            (FilterResult::Include, FilterResult::ExcludeSubtree) => {
                self.remove_subtree(old_node, new_node.tree, !new_node.is_hidden())
            }
            (FilterResult::Include, FilterResult::ExcludeNode) => self.remove_node(old_node),
            (FilterResult::ExcludeNode, FilterResult::ExcludeSubtree) => {
                for child in old_node.filtered_children(&filter) {
                    self.remove_subtree(&child, new_node.tree, false);
                }
            }
            (FilterResult::ExcludeSubtree, FilterResult::ExcludeNode) => {
                for child in new_node.filtered_children(&filter) {
                    self.add_subtree(&child);
                }
            }
            (FilterResult::Include, FilterResult::Include) => {
                let (old_wrap, new_wrap) = (NodeWrapper(old_node), NodeWrapper(new_node));
                let (old_ifaces, new_ifaces) = (old_wrap.interfaces(), new_wrap.interfaces());
                let kept = old_ifaces & new_ifaces;
                self.adapter
                    .unregister_interfaces(new_wrap.id(), old_ifaces ^ kept);
                self.adapter
                    .register_interfaces(new_node.id(), new_ifaces ^ kept);
                self.hypertext.mark_handled(new_node.id());
                let clips = old_node.clips_children() || new_node.clips_children();
                if clips {
                    for new_child in new_node.filtered_children(&filter) {
                        if old_node
                            .tree
                            .node_by_id(new_child.id())
                            .is_some_and(|old| filter(&old) == FilterResult::ExcludeSubtree)
                        {
                            self.add_subtree(&new_child);
                        }
                    }
                }
                let bounds = *self.adapter.context.read_root_window_bounds();
                new_wrap.notify_changes(&bounds, self.adapter, &old_wrap);
                if clips {
                    for old_child in old_node.filtered_children(&filter) {
                        if new_node
                            .tree
                            .node_by_id(old_child.id())
                            .is_some_and(|new| filter(&new) == FilterResult::ExcludeSubtree)
                        {
                            self.remove_subtree(&old_child, new_node.tree, false);
                        }
                    }
                }
                self.emit_text_selection_change(Some(old_node), new_node);
                if new_node.is_selected() != old_node.is_selected() {
                    self.enqueue_selection_changed_if_needed(new_node);
                }
            }
            (FilterResult::ExcludeNode, FilterResult::ExcludeNode)
            | (FilterResult::ExcludeSubtree, FilterResult::ExcludeSubtree) => {}
        }
    }

    fn focus_moved(&mut self, old_node: Option<&NodeRef<'_>>, new_node: Option<&NodeRef<'_>>) {
        if let (None, Some(new_node)) = (old_node, new_node) {
            if let Some(root_win) = root_window(new_node) {
                self.adapter.window_activated(&NodeWrapper(&root_win));
            }
        } else if let (Some(old_node), None) = (old_node, new_node)
            && let Some(root_win) = root_window(old_node)
        {
            self.adapter.window_deactivated(&NodeWrapper(&root_win));
        }
        if let Some(node) = new_node {
            self.adapter
                .emit_object_event(node.id(), ObjectEvent::StateChanged(State::Focused, true));
            self.emit_text_selection_change(None, node);
        }
        if let Some(node) = old_node {
            self.adapter
                .emit_object_event(node.id(), ObjectEvent::StateChanged(State::Focused, false));
        }
    }

    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.hypertext.record_old(node);
        if filter(node) == FilterResult::Include {
            self.remove_node(node);
        }
    }
}

fn root_window<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let root = node.root();
    matches!(root.role(), Role::AlertDialog | Role::Dialog | Role::Window).then_some(root)
}
