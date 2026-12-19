//! Single-layer Linux AT-SPI2 adapter, tree change handler, and lifecycle state machine.

use core::fmt::{self, Debug, Formatter};
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use rune_core::fx::FxHashSet;
use rune_dbus::WakeSender;

use crate::filter::{FilterResult, common_filter as filter};
use crate::geometry::Rect;
use crate::long_text::{content_key as long_content_key, long_text};
use crate::model::{NodeId, TreeUpdate};
use crate::roles::{ActionHandler, ActivationHandler, DeactivationHandler, Role};
use crate::tree::{
    A11yTree, BridgeChangeHandler, ChangeFlags, NodeRef, NoopChangeHandler,
    PASSWORD_MASKING_CHARACTER, SharedA11yTree, TreeView,
};

use super::context::{
    ActionDispatch, ActionHandlerMutex, AdapterContext, AppContext, Message,
    get_or_init_app_context, get_or_init_messages,
};
use super::node::PlatformNode;
#[cfg(test)]
use super::node::PlatformRoot;
use super::wire::{
    CacheEvent, DocumentEvent, Event, InterfaceSet, NodeIdOrRoot, ObjectEvent, Politeness, State,
    WindowBounds, WindowEvent,
};
use super::wrapper::NodeWrapper;

static NEXT_ADAPTER_ID: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn next_adapter_id() -> usize {
    NEXT_ADAPTER_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) enum TestSignal {
    RegisterInterfaces { id: NodeId, interfaces: InterfaceSet },
    UnregisterInterfaces { id: NodeId, interfaces: InterfaceSet },
    Event(Event),
}

pub(crate) enum EventSink {
    Channel(WakeSender<Message>),
    #[cfg(test)]
    Test(Arc<Mutex<Vec<TestSignal>>>),
}

impl EventSink {
    fn register_interfaces(&self, adapter: &TreeAdapter, id: NodeId, interfaces: InterfaceSet) {
        if interfaces.is_empty() { return; }
        match self {
            Self::Channel(tx) => {
                drop(tx.try_send(Message::RegisterInterfaces { node: adapter.platform_node(id), interfaces }));
            }
            #[cfg(test)]
            Self::Test(log) => log.lock().unwrap().push(TestSignal::RegisterInterfaces { id, interfaces }),
        }
    }

    fn unregister_interfaces(&self, adapter: &TreeAdapter, id: NodeId, interfaces: InterfaceSet) {
        if interfaces.is_empty() { return; }
        match self {
            Self::Channel(tx) => {
                drop(tx.try_send(Message::UnregisterInterfaces { adapter_id: adapter.id(), node_id: id, interfaces }));
            }
            #[cfg(test)]
            Self::Test(log) => log.lock().unwrap().push(TestSignal::UnregisterInterfaces { id, interfaces }),
        }
    }

    fn emit_event(&self, adapter: &TreeAdapter, event: Event) {
        match self {
            Self::Channel(tx) => match event {
                Event::Cache(CacheEvent::Added(id)) => {
                    drop(tx.try_send(Message::EmitCacheAdd { node: adapter.platform_node(id) }));
                }
                Event::Cache(CacheEvent::Removed(id)) => {
                    drop(tx.try_send(Message::EmitCacheRemove { adapter_id: adapter.id(), node_id: id }));
                }
                event => {
                    drop(tx.try_send(Message::EmitEvent { adapter_id: adapter.id(), event }));
                }
            },
            #[cfg(test)]
            Self::Test(log) => log.lock().unwrap().push(TestSignal::Event(event)),
        }
    }
}

fn node_text<'a>(node: &NodeRef<'a>) -> Option<Cow<'a, str>> {
    if node.supports_text_ranges() {
        let text = node.document_range().text();
        Some(Cow::Owned(if node.is_password_input() {
            core::iter::repeat_n(PASSWORD_MASKING_CHARACTER, text.chars().count()).collect()
        } else {
            text
        }))
    } else if let Some((text, _)) = long_text(node) {
        Some(Cow::Borrowed(text.0))
    } else {
        // Never read raw `node.data().value()` so unmasked password inputs stay redacted.
        node.is_text_input().then_some(Cow::Borrowed(""))
    }
}

fn node_selection_state(node: &NodeRef<'_>) -> Option<(Option<(usize, usize)>, Option<usize>)> {
    if node.supports_text_ranges() {
        let span = node
            .text_selection()
            .filter(|range| !range.is_degenerate())
            .map(|r| (r.start().to_global_usv_index(), r.end().to_global_usv_index()));
        let focus = node.text_selection_focus().map(|f| f.to_global_usv_index());
        Some((span, focus))
    } else if let Some((text, selection)) = long_text(node) {
        let key = long_content_key(node);
        let anchor = text.clamp(selection.anchor.character_index);
        let focus = text.clamp(selection.focus.character_index);
        let span = (anchor != focus).then(|| {
            let (start, len) = text.usv_span_with(anchor, focus, key);
            (start, start + len)
        });
        let focus_usv = match span {
            Some((start, end)) => Some(if focus <= anchor { start } else { end }),
            None => Some(text.usv_with(focus, key)),
        };
        Some((span, focus_usv))
    } else {
        None
    }
}

fn is_included_in(tree: TreeView<'_>, id: NodeId) -> bool {
    tree.node_by_id(id).is_some_and(|node| filter(&node) == FilterResult::Include)
}

fn selection_container_id(node: &NodeRef<'_>) -> Option<NodeId> {
    if !node.is_item_like() { return None; }
    let c = node.selection_container(&filter)?;
    c.is_container_with_selectable_children().then_some(c.id())
}

struct AdapterChangeHandler<'a> {
    adapter: &'a TreeAdapter,
    added_nodes: HashSet<NodeId>,
    removed_nodes: HashSet<NodeId>,
    deferred_removals: Vec<(NodeId, InterfaceSet, Option<NodeId>)>,
    checked_text_change: FxHashSet<NodeId>,
    selection_changed: FxHashSet<NodeId>,
    hypertext: super::hypertext::HypertextTracker,
}

impl<'a> AdapterChangeHandler<'a> {
    fn new(adapter: &'a TreeAdapter) -> Self {
        Self {
            adapter,
            added_nodes: HashSet::new(),
            removed_nodes: HashSet::new(),
            deferred_removals: Vec::new(),
            checked_text_change: FxHashSet::default(),
            selection_changed: FxHashSet::default(),
            hypertext: super::hypertext::HypertextTracker::default(),
        }
    }

    fn add_node(&mut self, node: &NodeRef<'_>) {
        let id = node.id();
        if !self.added_nodes.insert(id) { return; }
        let wrapper = NodeWrapper(node);
        self.adapter.register_interfaces(id, wrapper.interfaces());
        self.adapter.emit_cache_added(id);
        if node.is_root() && node.role() == Role::Window {
            let idx = self.adapter.context.read_app_context().adapter_index(self.adapter.id).unwrap();
            self.adapter.window_created(idx, id);
        }
        let live = wrapper.live();
        if live != Politeness::None && let Some(name) = wrapper.name() {
            self.adapter.emit_object_event(id, ObjectEvent::Announcement(name, live));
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

    fn emit_removed(&mut self, id: NodeId, interfaces: InterfaceSet, is_window_root: bool) -> bool {
        if !self.removed_nodes.insert(id) { return false; }
        if is_window_root { self.adapter.window_destroyed(id); }
        self.adapter.emit_object_event(id, ObjectEvent::StateChanged(State::Defunct, true));
        self.adapter.emit_cache_removed(id);
        self.adapter.unregister_interfaces(id, interfaces);
        true
    }

    fn remove_node(&mut self, node: &NodeRef<'_>) {
        let is_win = node.is_root() && node.role() == Role::Window;
        if self.emit_removed(node.id(), NodeWrapper(node).interfaces(), is_win) && node.is_selected() == Some(true) {
            self.enqueue_selection_changed_if_needed(node);
        }
    }

    fn remove_subtree(&mut self, node: &NodeRef<'_>, new_tree: TreeView<'_>, defer: bool) {
        for child in node.filtered_children(&filter) { self.remove_subtree(&child, new_tree, defer); }
        let id = node.id();
        if is_included_in(new_tree, id) || self.removed_nodes.contains(&id) { return; }
        if defer {
            let container = if node.is_selected() == Some(true) { selection_container_id(node) } else { None };
            self.deferred_removals.push((id, NodeWrapper(node).interfaces(), container));
        } else {
            self.remove_node(node);
        }
    }

    fn emit_text_change_if_needed_parent(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>) {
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
        if old_text.as_ref() == new_text.as_ref() { return; }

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
        if let Ok(length) = i32::try_from(old_content.chars().count()) && length > 0 {
            self.adapter.emit_object_event(id, ObjectEvent::TextRemoved {
                start_index: prefix_usv_count,
                length,
                content: old_content.to_string(),
            });
        }
        let new_content = &new_text[prefix_byte_count..new_text.len() - suffix_byte_count];
        if let Ok(length) = i32::try_from(new_content.chars().count()) && length > 0 {
            self.adapter.emit_object_event(id, ObjectEvent::TextInserted {
                start_index: prefix_usv_count,
                length,
                content: new_content.to_string(),
            });
        }
    }

    fn emit_text_change_if_needed(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>) {
        if matches!(new_node.role(), Role::TextRun | Role::GenericContainer) {
            if let (Some(old_p), Some(new_p)) = (old_node.filtered_parent(&filter), new_node.filtered_parent(&filter)) {
                self.emit_text_change_if_needed_parent(&old_p, &new_p);
            }
        } else {
            self.emit_text_change_if_needed_parent(old_node, new_node);
        }
    }

    fn emit_text_selection_change(&self, old_node: Option<&NodeRef<'_>>, new_node: &NodeRef<'_>) {
        let Some((new_span, new_focus)) = node_selection_state(new_node) else { return; };
        let Some(old_node) = old_node else {
            if new_span.is_some() {
                self.adapter.emit_object_event(new_node.id(), ObjectEvent::TextSelectionChanged);
            }
            if let Some(offset) = new_focus.and_then(|o| i32::try_from(o).ok()) {
                self.adapter.emit_object_event(new_node.id(), ObjectEvent::CaretMoved(offset));
            }
            return;
        };
        if !old_node.is_focused() { return; }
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
            self.adapter.emit_object_event(new_node.id(), ObjectEvent::TextSelectionChanged);
        }
        if old_focus != new_focus && let Some(offset) = new_focus.and_then(|o| i32::try_from(o).ok()) {
            self.adapter.emit_object_event(new_node.id(), ObjectEvent::CaretMoved(offset));
        }
    }

    fn enqueue_selection_changed_if_needed(&mut self, node: &NodeRef<'_>) {
        if let Some(id) = selection_container_id(node) { self.selection_changed.insert(id); }
    }

    fn finish(&mut self) {
        for (id, interfaces, container) in core::mem::take(&mut self.deferred_removals) {
            if self.emit_removed(id, interfaces, false) && let Some(c) = container {
                self.selection_changed.insert(c);
            }
        }
        self.hypertext.reconcile(
            &self.added_nodes,
            &self.removed_nodes,
            |id, iface| self.adapter.register_interfaces(id, iface),
            |id, iface| self.adapter.unregister_interfaces(id, iface),
        );
        for &id in &self.selection_changed {
            if !self.removed_nodes.contains(&id) {
                self.adapter.emit_object_event(id, ObjectEvent::SelectionChanged);
            }
        }
    }
}

impl BridgeChangeHandler for AdapterChangeHandler<'_> {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.hypertext.record_new(node);
        if filter(node) == FilterResult::Include { self.add_node(node); }
    }

    fn node_updated(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>, _flags: ChangeFlags) {
        self.hypertext.record_old(old_node);
        self.hypertext.record_new(new_node);
        self.emit_text_change_if_needed(old_node, new_node);
        match (filter(old_node), filter(new_node)) {
            (FilterResult::ExcludeSubtree, FilterResult::Include) => self.add_subtree(new_node),
            (FilterResult::ExcludeNode, FilterResult::Include) => self.add_node(new_node),
            (FilterResult::Include, FilterResult::ExcludeSubtree) => self.remove_subtree(old_node, new_node.tree, !new_node.is_hidden()),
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
                self.adapter.unregister_interfaces(new_wrap.id(), old_ifaces ^ kept);
                self.adapter.register_interfaces(new_node.id(), new_ifaces ^ kept);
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
            self.adapter.emit_object_event(node.id(), ObjectEvent::StateChanged(State::Focused, true));
            self.emit_text_selection_change(None, node);
        }
        if let Some(node) = old_node {
            self.adapter.emit_object_event(node.id(), ObjectEvent::StateChanged(State::Focused, false));
        }
    }

    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.hypertext.record_old(node);
        if filter(node) == FilterResult::Include { self.remove_node(node); }
    }
}

fn root_window<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let root = node.root();
    matches!(root.role(), Role::AlertDialog | Role::Dialog | Role::Window).then_some(root)
}

pub(crate) struct TreeAdapter {
    id: usize,
    sink: EventSink,
    context: Arc<AdapterContext>,
}

impl Debug for TreeAdapter {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("TreeAdapter").field("id", &self.id).field("context", &self.context).finish()
    }
}

impl TreeAdapter {
    pub(crate) fn new(
        id: usize,
        app_context: &Arc<RwLock<AppContext>>,
        sink: EventSink,
        initial_state: TreeUpdate,
        is_window_focused: bool,
        root_window_bounds: WindowBounds,
        action_handler: Arc<dyn ActionDispatch>,
    ) -> Self {
        let shared = SharedA11yTree::new(A11yTree::new(initial_state, is_window_focused));
        Self::from_shared(
            id,
            app_context,
            sink,
            shared,
            root_window_bounds,
            action_handler,
        )
    }

    pub(crate) fn from_shared(
        id: usize,
        app_context: &Arc<RwLock<AppContext>>,
        sink: EventSink,
        shared: SharedA11yTree,
        root_window_bounds: WindowBounds,
        action_handler: Arc<dyn ActionDispatch>,
    ) -> Self {
        let focus_id = shared.read().focus().map(|n| n.id());
        let context =
            AdapterContext::with_shared_tree(app_context, shared, action_handler, root_window_bounds);
        context.write_app_context().push_adapter(id, &context);
        let adapter = Self { id, sink, context };
        adapter.register_tree();
        if let Some(focus_id) = focus_id {
            {
                let tree = adapter.context.read_tree();
                let root = tree.root();
                if root.role() == Role::Window {
                    adapter.window_activated(&NodeWrapper(&root));
                }
            }
            adapter.emit_object_event(focus_id, ObjectEvent::StateChanged(State::Focused, true));
        }
        adapter
    }

    fn register_tree(&self) {
        fn add_children(node: NodeRef<'_>, to_add: &mut Vec<(NodeId, InterfaceSet)>) {
            for child in node.filtered_children(&filter) {
                to_add.push((child.id(), NodeWrapper(&child).interfaces()));
                add_children(child, to_add);
            }
        }
        let mut objects_to_add = Vec::new();
        let (adapter_index, root_id, is_window) = {
            let tree = self.context.read_tree();
            let mut app_context = self.context.write_app_context();
            app_context.toolkit_name = Some(tree.toolkit_name());
            app_context.toolkit_version = tree.toolkit_version();
            let adapter_index = app_context.adapter_index(self.id).unwrap();
            let root = tree.root();
            let root_id = root.id();
            let is_window = root.role() == Role::Window;
            objects_to_add.push((root_id, NodeWrapper(&root).interfaces()));
            add_children(root, &mut objects_to_add);
            (adapter_index, root_id, is_window)
        };
        for (id, interfaces) in objects_to_add {
            self.register_interfaces(id, interfaces);
        }
        if is_window {
            self.window_created(adapter_index, root_id);
        }
    }

    pub(crate) fn platform_node(&self, id: NodeId) -> PlatformNode { PlatformNode::new(&self.context, self.id, id) }
    #[cfg(test)] pub(crate) fn root_id(&self) -> NodeId { self.context.read_tree().root_id() }
    #[cfg(test)] pub(crate) fn platform_root(&self) -> PlatformRoot { PlatformRoot::new(&self.context.app_context) }
    fn register_interfaces(&self, id: NodeId, new_interfaces: InterfaceSet) { self.sink.register_interfaces(self, id, new_interfaces); }
    fn unregister_interfaces(&self, id: NodeId, old_interfaces: InterfaceSet) { self.sink.unregister_interfaces(self, id, old_interfaces); }
    pub(crate) fn emit_object_event(&self, target: NodeId, event: ObjectEvent) {
        self.sink.emit_event(self, Event::Object { target: NodeIdOrRoot::Node(target), event });
    }
    fn emit_root_object_event(&self, event: ObjectEvent) {
        self.sink.emit_event(self, Event::Object { target: NodeIdOrRoot::Root, event });
    }
    pub(crate) fn emit_document_event(&self, target: NodeId, event: DocumentEvent) {
        self.sink.emit_event(self, Event::Document { target, event });
    }
    fn emit_cache_added(&self, target: NodeId) { self.sink.emit_event(self, Event::Cache(CacheEvent::Added(target))); }
    fn emit_cache_removed(&self, target: NodeId) { self.sink.emit_event(self, Event::Cache(CacheEvent::Removed(target))); }
    pub(crate) fn set_root_window_bounds(&mut self, new_bounds: WindowBounds) { *self.context.root_window_bounds.write().unwrap() = new_bounds; }

    fn run_update(&mut self, apply: impl FnOnce(&mut A11yTree, &mut AdapterChangeHandler<'_>)) {
        let mut handler = AdapterChangeHandler::new(self);
        apply(&mut self.context.write_tree(), &mut handler);
        handler.finish();
    }
    pub(crate) fn update(&mut self, update: TreeUpdate) {
        self.run_update(|t, h| t.apply_update(update, h));
    }
    pub(crate) fn commit_shared_with(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) {
        if !self.context.tree.ptr_eq(shared) {
            *shared = self.context.tree.clone();
        }
        self.run_update(|t, h| apply(t, h));
    }
    pub(crate) fn update_window_focus_state(&mut self, is_focused: bool) {
        self.run_update(|t, h| t.update_host_focus(is_focused, h));
    }

    fn window_created(&self, adapter_index: usize, window: NodeId) {
        self.emit_root_object_event(ObjectEvent::ChildAdded(adapter_index, window));
    }

    fn window_activated(&self, window: &NodeWrapper<'_>) {
        self.sink.emit_event(self, Event::Window {
            target: window.id(),
            name: window.name().unwrap_or_default(),
            event: WindowEvent::Activated,
        });
        self.emit_object_event(window.id(), ObjectEvent::StateChanged(State::Active, true));
        self.emit_root_object_event(ObjectEvent::ActiveDescendantChanged(window.id()));
    }

    fn window_deactivated(&self, window: &NodeWrapper<'_>) {
        self.sink.emit_event(self, Event::Window {
            target: window.id(),
            name: window.name().unwrap_or_default(),
            event: WindowEvent::Deactivated,
        });
        self.emit_object_event(window.id(), ObjectEvent::StateChanged(State::Active, false));
    }

    fn window_destroyed(&self, window: NodeId) { self.emit_root_object_event(ObjectEvent::ChildRemoved(window)); }
    pub(crate) fn id(&self) -> usize { self.id }
    pub(crate) fn is_window_focused(&self) -> bool { self.context.read_tree().is_host_focused() }
    pub(crate) fn root_window_bounds(&self) -> WindowBounds { *self.context.read_root_window_bounds() }
    pub(crate) fn action_handler(&self) -> Arc<dyn ActionDispatch> { Arc::clone(&self.context.action_handler) }
}

impl Drop for TreeAdapter {
    fn drop(&mut self) {
        fn collect_bottom_up(node: NodeRef<'_>, out: &mut Vec<(NodeId, InterfaceSet)>) {
            for child in node.filtered_children(&filter) {
                collect_bottom_up(child, out);
            }
            out.push((node.id(), NodeWrapper(&node).interfaces()));
        }
        let mut to_remove = Vec::new();
        let (root_id, is_window) = {
            let tree = self.context.read_tree();
            let root = tree.root();
            collect_bottom_up(root, &mut to_remove);
            (root.id(), root.role() == Role::Window)
        };
        if is_window { self.window_destroyed(root_id); }
        for (id, interfaces) in to_remove {
            self.emit_object_event(id, ObjectEvent::StateChanged(State::Defunct, true));
            self.emit_cache_removed(id);
            self.unregister_interfaces(id, interfaces);
        }
        self.context.write_app_context().remove_adapter(self.id);
    }
}

pub(crate) enum AdapterState {
    Inactive { is_window_focused: bool, root_window_bounds: WindowBounds, action_handler: Arc<dyn ActionDispatch> },
    Pending { is_window_focused: bool, root_window_bounds: WindowBounds, action_handler: Arc<dyn ActionDispatch> },
    Active(TreeAdapter),
}

impl Debug for AdapterState {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inactive { is_window_focused, root_window_bounds, .. } => f
                .debug_struct("Inactive")
                .field("is_window_focused", is_window_focused)
                .field("root_window_bounds", root_window_bounds)
                .finish(),
            Self::Pending { is_window_focused, root_window_bounds, .. } => f
                .debug_struct("Pending")
                .field("is_window_focused", is_window_focused)
                .field("root_window_bounds", root_window_bounds)
                .finish(),
            Self::Active(active) => f.debug_tuple("Active").field(active).finish(),
        }
    }
}

/// Top-level Linux AT-SPI2 adapter for one window or layer-shell surface.
///
/// The D-Bus session connection and `poll(2)` worker thread start lazily on the first
/// [`Adapter::new`] call, never during process startup before a window opens.
#[derive(Debug)]
pub struct Adapter {
    messages: WakeSender<Message>,
    id: usize,
    state: Arc<Mutex<AdapterState>>,
}

impl Adapter {
    pub fn new(
        activation_handler: impl ActivationHandler + Send + 'static,
        action_handler: impl ActionHandler + Send + 'static,
        deactivation_handler: impl DeactivationHandler + Send + 'static,
    ) -> Self {
        let id = next_adapter_id();
        let messages = get_or_init_messages();
        let state = Arc::new(Mutex::new(AdapterState::Inactive {
            is_window_focused: false,
            root_window_bounds: WindowBounds::default(),
            action_handler: Arc::new(ActionHandlerMutex::new(action_handler)),
        }));
        let adapter = Self { messages, id, state: Arc::clone(&state) };
        drop(adapter.messages.try_send(Message::AddAdapter {
            id,
            activation_handler: Box::new(activation_handler),
            deactivation_handler: Box::new(deactivation_handler),
            state,
        }));
        adapter
    }

    pub fn set_root_window_bounds(&mut self, outer: Rect, inner: Rect) {
        let new_bounds = WindowBounds::new(outer, inner);
        let mut state = self.state.lock().unwrap();
        match &mut *state {
            AdapterState::Inactive { root_window_bounds, .. }
            | AdapterState::Pending { root_window_bounds, .. } => *root_window_bounds = new_bounds,
            AdapterState::Active(active) => active.set_root_window_bounds(new_bounds),
        }
    }

    pub fn update_if_active(&mut self, update_factory: impl FnOnce() -> TreeUpdate) {
        let mut state = self.state.lock().unwrap();
        match &mut *state {
            AdapterState::Inactive { .. } => (),
            AdapterState::Pending { is_window_focused, root_window_bounds, action_handler } => {
                let update = update_factory();
                if update.tree.is_none() {
                    return;
                }
                let active = TreeAdapter::new(
                    self.id,
                    get_or_init_app_context(),
                    EventSink::Channel(self.messages.clone()),
                    update,
                    *is_window_focused,
                    *root_window_bounds,
                    Arc::clone(action_handler),
                );
                *state = AdapterState::Active(active);
            }
            AdapterState::Active(active) => active.update(update_factory()),
        }
    }

    pub fn commit_shared_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut A11yTree),
        apply_diff: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) {
        let mut state = self.state.lock().unwrap();
        match &mut *state {
            AdapterState::Inactive { .. } => {
                drop(state);
                apply_reset(&mut shared.write());
            }
            AdapterState::Pending {
                is_window_focused,
                root_window_bounds,
                action_handler,
            } => {
                {
                    let mut tree = shared.write();
                    apply_reset(&mut tree);
                    tree.set_host_focused(*is_window_focused);
                }
                let active = TreeAdapter::from_shared(
                    self.id,
                    get_or_init_app_context(),
                    EventSink::Channel(self.messages.clone()),
                    shared.clone(),
                    *root_window_bounds,
                    Arc::clone(action_handler),
                );
                *state = AdapterState::Active(active);
            }
            AdapterState::Active(active) => active.commit_shared_with(shared, apply_diff),
        }
    }

    pub fn commit_shared_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) {
        let mut state = self.state.lock().unwrap();
        match &mut *state {
            AdapterState::Inactive { .. } | AdapterState::Pending { .. } => {
                drop(state);
                apply(&mut shared.write(), &mut NoopChangeHandler);
            }
            AdapterState::Active(active) => active.commit_shared_with(shared, apply),
        }
    }

    pub fn update_window_focus_state(&mut self, is_focused: bool) {
        let mut state = self.state.lock().unwrap();
        match &mut *state {
            AdapterState::Inactive { is_window_focused, .. }
            | AdapterState::Pending { is_window_focused, .. } => *is_window_focused = is_focused,
            AdapterState::Active(active) => active.update_window_focus_state(is_focused),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_pending_for_test(
        action_handler: impl ActionHandler + Send + 'static,
    ) -> (Self, rune_dbus::WakeReceiver<Message>) {
        let (messages, rx) = rune_dbus::wake_channel().expect("create test wakeup channel");
        let id = next_adapter_id();
        let state = Arc::new(Mutex::new(AdapterState::Pending {
            is_window_focused: false,
            root_window_bounds: WindowBounds::default(),
            action_handler: Arc::new(ActionHandlerMutex::new(action_handler)),
        }));
        (Self { messages, id, state }, rx)
    }

    #[cfg(test)]
    pub(crate) fn is_pending_for_test(&self) -> bool {
        matches!(*self.state.lock().unwrap(), AdapterState::Pending { .. })
    }

    #[cfg(test)]
    pub(crate) fn is_active_for_test(&self) -> bool {
        matches!(*self.state.lock().unwrap(), AdapterState::Active(_))
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        drop(self.messages.try_send(Message::RemoveAdapter { id: self.id }));
    }
}
