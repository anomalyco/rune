//! Single-layer Linux AT-SPI2 adapter, buffered event emission, and lifecycle state machine.

use core::fmt::{self, Debug, Formatter};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use rune_dbus::WakeSender;

use crate::filter::common_filter as filter;
use crate::geometry::Rect;
use crate::long_text::{content_key as long_content_key, long_text};
use crate::model::{NodeId, TreeUpdate};
use crate::roles::{ActionHandler, ActivationHandler, DeactivationHandler, Role};
use crate::tree::{
    A11yTree, BridgeChangeHandler, NodeRef, NoopChangeHandler, PASSWORD_MASKING_CHARACTER,
    SharedA11yTree,
};

use super::context::{
    ActionDispatch, ActionHandlerMutex, AdapterContext, AppContext, Message,
    get_or_init_app_context, get_or_init_messages,
};
use super::handler::AdapterChangeHandler;
use super::node::PlatformNode;
#[cfg(test)]
use super::node::PlatformRoot;
use super::wire::{
    CacheEvent, DocumentEvent, Event, InterfaceSet, NodeIdOrRoot, ObjectEvent, State, WindowBounds,
    WindowEvent,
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
    /// Temporary per-update buffer used so `SharedA11yTree` write locks and `Adapter::state` drop
    /// strictly before pushing `Message`s into `WakeSender<Message>`.
    Buffer(Mutex<Vec<Message>>),
    #[cfg(test)]
    Test(Arc<Mutex<Vec<TestSignal>>>),
}

impl EventSink {
    fn register_interfaces(&self, adapter: &TreeAdapter, id: NodeId, interfaces: InterfaceSet) {
        if interfaces.is_empty() {
            return;
        }
        match self {
            Self::Channel(tx) => {
                drop(tx.try_send(Message::RegisterInterfaces {
                    node: adapter.platform_node(id),
                    interfaces,
                }));
            }
            Self::Buffer(buf) => {
                buf.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Message::RegisterInterfaces {
                        node: adapter.platform_node(id),
                        interfaces,
                    });
            }
            #[cfg(test)]
            Self::Test(log) => log
                .lock()
                .unwrap()
                .push(TestSignal::RegisterInterfaces { id, interfaces }),
        }
    }

    fn unregister_interfaces(&self, adapter: &TreeAdapter, id: NodeId, interfaces: InterfaceSet) {
        if interfaces.is_empty() {
            return;
        }
        match self {
            Self::Channel(tx) => {
                drop(tx.try_send(Message::UnregisterInterfaces {
                    adapter_id: adapter.id(),
                    node_id: id,
                    interfaces,
                }));
            }
            Self::Buffer(buf) => {
                buf.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Message::UnregisterInterfaces {
                        adapter_id: adapter.id(),
                        node_id: id,
                        interfaces,
                    });
            }
            #[cfg(test)]
            Self::Test(log) => log
                .lock()
                .unwrap()
                .push(TestSignal::UnregisterInterfaces { id, interfaces }),
        }
    }

    fn emit_event(&self, adapter: &TreeAdapter, event: Event) {
        let to_msg = |event| match event {
            Event::Cache(CacheEvent::Added(id)) => Message::EmitCacheAdd {
                node: adapter.platform_node(id),
            },
            Event::Cache(CacheEvent::Removed(id)) => Message::EmitCacheRemove {
                adapter_id: adapter.id(),
                node_id: id,
            },
            event => Message::EmitEvent {
                adapter_id: adapter.id(),
                event,
            },
        };
        match self {
            Self::Channel(tx) => drop(tx.try_send(to_msg(event))),
            Self::Buffer(buf) => buf.lock().unwrap_or_else(|e| e.into_inner()).push(to_msg(event)),
            #[cfg(test)]
            Self::Test(log) => log.lock().unwrap().push(TestSignal::Event(event)),
        }
    }
}

pub(super) fn node_text<'a>(node: &NodeRef<'a>) -> Option<Cow<'a, str>> {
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

pub(super) fn node_selection_state(
    node: &NodeRef<'_>,
) -> Option<(Option<(usize, usize)>, Option<usize>)> {
    if node.supports_text_ranges() {
        let span = node
            .text_selection()
            .filter(|range| !range.is_degenerate())
            .map(|r| (r.start().to_global_usv_index(), r.end().to_global_usv_index()));
        let focus = node
            .text_selection_focus()
            .map(|f| f.to_global_usv_index());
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

pub(crate) struct TreeAdapter {
    pub(super) id: usize,
    sink: EventSink,
    pub(super) context: Arc<AdapterContext>,
}

impl Debug for TreeAdapter {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("TreeAdapter")
            .field("id", &self.id)
            .field("context", &self.context)
            .finish()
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
        let context = AdapterContext::with_shared_tree(
            app_context,
            shared,
            action_handler,
            root_window_bounds,
        );
        context.write_app_context().push_adapter(id, &context);
        let adapter = Self { id, sink, context };
        adapter.register_tree();
        if let Some(focus_id) = focus_id {
            let activated = {
                let tree = adapter.context.read_tree();
                let root = tree.root();
                (root.role() == Role::Window)
                    .then(|| (root.id(), NodeWrapper(&root).name().unwrap_or_default()))
            };
            if let Some((win_id, name)) = activated {
                adapter.emit_window_activated(win_id, name);
            }
            adapter.emit_object_event(focus_id, ObjectEvent::StateChanged(State::Focused, true));
        }
        adapter
    }

    fn from_shared_buffered(
        id: usize,
        app_context: &Arc<RwLock<AppContext>>,
        messages: WakeSender<Message>,
        shared: SharedA11yTree,
        root_window_bounds: WindowBounds,
        action_handler: Arc<dyn ActionDispatch>,
    ) -> (Self, Vec<Message>) {
        let mut adapter = Self::from_shared(
            id,
            app_context,
            EventSink::Buffer(Mutex::new(Vec::new())),
            shared,
            root_window_bounds,
            action_handler,
        );
        let queued = match core::mem::replace(&mut adapter.sink, EventSink::Channel(messages)) {
            EventSink::Buffer(buf) => buf.into_inner().unwrap_or_else(|e| e.into_inner()),
            _ => Vec::new(),
        };
        (adapter, queued)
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

    pub(crate) fn platform_node(&self, id: NodeId) -> PlatformNode {
        PlatformNode::new(&self.context, self.id, id)
    }
    #[cfg(test)]
    pub(crate) fn root_id(&self) -> NodeId {
        self.context.read_tree().root_id()
    }
    #[cfg(test)]
    pub(crate) fn platform_root(&self) -> PlatformRoot {
        PlatformRoot::new(&self.context.app_context)
    }
    pub(super) fn register_interfaces(&self, id: NodeId, new_interfaces: InterfaceSet) {
        self.sink.register_interfaces(self, id, new_interfaces);
    }
    pub(super) fn unregister_interfaces(&self, id: NodeId, old_interfaces: InterfaceSet) {
        self.sink.unregister_interfaces(self, id, old_interfaces);
    }
    pub(crate) fn emit_object_event(&self, target: NodeId, event: ObjectEvent) {
        self.sink.emit_event(
            self,
            Event::Object {
                target: NodeIdOrRoot::Node(target),
                event,
            },
        );
    }
    fn emit_root_object_event(&self, event: ObjectEvent) {
        self.sink.emit_event(
            self,
            Event::Object {
                target: NodeIdOrRoot::Root,
                event,
            },
        );
    }
    pub(crate) fn emit_document_event(&self, target: NodeId, event: DocumentEvent) {
        self.sink
            .emit_event(self, Event::Document { target, event });
    }
    pub(super) fn emit_cache_added(&self, target: NodeId) {
        self.sink
            .emit_event(self, Event::Cache(CacheEvent::Added(target)));
    }
    pub(super) fn emit_cache_removed(&self, target: NodeId) {
        self.sink
            .emit_event(self, Event::Cache(CacheEvent::Removed(target)));
    }
    pub(crate) fn set_root_window_bounds(&mut self, new_bounds: WindowBounds) {
        *self.context.root_window_bounds.write().unwrap() = new_bounds;
    }

    #[cfg(test)]
    fn flush_sink_messages(&self, msgs: Vec<Message>) {
        if let EventSink::Channel(tx) = &self.sink {
            for msg in msgs {
                drop(tx.try_send(msg));
            }
        }
    }

    fn run_update(
        &mut self,
        apply: impl FnOnce(&mut A11yTree, &mut AdapterChangeHandler<'_>),
    ) -> Vec<Message> {
        let saved = matches!(self.sink, EventSink::Channel(_)).then(|| {
            core::mem::replace(&mut self.sink, EventSink::Buffer(Mutex::new(Vec::new())))
        });
        let mut handler = AdapterChangeHandler::new(self);
        {
            let mut tree = self.context.write_tree();
            apply(&mut tree, &mut handler);
        }
        handler.finish();
        if let Some(orig) = saved {
            match core::mem::replace(&mut self.sink, orig) {
                EventSink::Buffer(buf) => buf.into_inner().unwrap_or_else(|e| e.into_inner()),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        }
    }

    #[cfg(test)]
    pub(crate) fn update(&mut self, update: TreeUpdate) {
        let msgs = self.run_update(|t, h| t.apply_update(update, h));
        self.flush_sink_messages(msgs);
    }

    fn update_deferred(&mut self, update: TreeUpdate) -> Vec<Message> {
        self.run_update(|t, h| t.apply_update(update, h))
    }

    pub(crate) fn commit_shared_with(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Vec<Message> {
        if !self.context.tree.ptr_eq(shared) {
            *shared = self.context.tree.clone();
        }
        self.run_update(|t, h| apply(t, h))
    }

    #[cfg(test)]
    pub(crate) fn update_window_focus_state(&mut self, is_focused: bool) {
        let msgs = self.run_update(|t, h| t.update_host_focus(is_focused, h));
        self.flush_sink_messages(msgs);
    }

    fn update_window_focus_deferred(&mut self, is_focused: bool) -> Vec<Message> {
        self.run_update(|t, h| t.update_host_focus(is_focused, h))
    }

    pub(super) fn window_created(&self, adapter_index: usize, window: NodeId) {
        self.emit_root_object_event(ObjectEvent::ChildAdded(adapter_index, window));
    }

    fn emit_window_activated(&self, target: NodeId, name: String) {
        self.sink.emit_event(
            self,
            Event::Window {
                target,
                name,
                event: WindowEvent::Activated,
            },
        );
        self.emit_object_event(target, ObjectEvent::StateChanged(State::Active, true));
        self.emit_root_object_event(ObjectEvent::ActiveDescendantChanged(target));
    }

    pub(super) fn window_activated(&self, window: &NodeWrapper<'_>) {
        self.emit_window_activated(window.id(), window.name().unwrap_or_default());
    }

    pub(super) fn window_deactivated(&self, window: &NodeWrapper<'_>) {
        self.sink.emit_event(
            self,
            Event::Window {
                target: window.id(),
                name: window.name().unwrap_or_default(),
                event: WindowEvent::Deactivated,
            },
        );
        self.emit_object_event(window.id(), ObjectEvent::StateChanged(State::Active, false));
    }

    pub(super) fn window_destroyed(&self, window: NodeId) {
        self.emit_root_object_event(ObjectEvent::ChildRemoved(window));
    }
    pub(crate) fn id(&self) -> usize {
        self.id
    }
    pub(crate) fn is_window_focused(&self) -> bool {
        self.context.read_tree().is_host_focused()
    }
    pub(crate) fn root_window_bounds(&self) -> WindowBounds {
        *self.context.read_root_window_bounds()
    }
    pub(crate) fn action_handler(&self) -> Arc<dyn ActionDispatch> {
        Arc::clone(&self.context.action_handler)
    }
}

impl Drop for TreeAdapter {
    fn drop(&mut self) {
        fn collect_bottom_up(root: NodeRef<'_>, out: &mut Vec<(NodeId, InterfaceSet)>) {
            let mut stack = vec![(root, false)];
            while let Some((node, visited)) = stack.pop() {
                if visited {
                    out.push((node.id(), NodeWrapper(&node).interfaces()));
                } else {
                    stack.push((node, true));
                    stack.extend(node.filtered_children(&filter).rev().map(|c| (c, false)));
                }
            }
        }
        let mut to_remove = Vec::new();
        let (root_id, is_window) = {
            let tree = self.context.read_tree();
            let root = tree.root();
            collect_bottom_up(root, &mut to_remove);
            (root.id(), root.role() == Role::Window)
        };
        if is_window {
            self.window_destroyed(root_id);
        }
        for (id, interfaces) in to_remove {
            self.emit_object_event(id, ObjectEvent::StateChanged(State::Defunct, true));
            self.emit_cache_removed(id);
            self.unregister_interfaces(id, interfaces);
        }
        self.context.write_app_context().remove_adapter(self.id);
    }
}

pub(crate) enum AdapterState {
    Inactive {
        is_window_focused: bool,
        root_window_bounds: WindowBounds,
        action_handler: Arc<dyn ActionDispatch>,
    },
    Pending {
        is_window_focused: bool,
        root_window_bounds: WindowBounds,
        action_handler: Arc<dyn ActionDispatch>,
    },
    Active(TreeAdapter),
}

impl Debug for AdapterState {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inactive {
                is_window_focused,
                root_window_bounds,
                ..
            } => f
                .debug_struct("Inactive")
                .field("is_window_focused", is_window_focused)
                .field("root_window_bounds", root_window_bounds)
                .finish(),
            Self::Pending {
                is_window_focused,
                root_window_bounds,
                ..
            } => f
                .debug_struct("Pending")
                .field("is_window_focused", is_window_focused)
                .field("root_window_bounds", root_window_bounds)
                .finish(),
            Self::Active(active) => f.debug_tuple("Active").field(active).finish(),
        }
    }
}

/// Buffered AT-SPI2 wakeup messages returned from deferred [`Adapter`] mutations so callers
/// holding an outer mutex can drop it strictly before invoking `WakeSender::try_send`.
#[must_use = "pending AT-SPI2 messages must be flushed outside locks"]
pub struct PendingMessages {
    sender: WakeSender<Message>,
    messages: Vec<Message>,
}

impl PendingMessages {
    /// Returns `true` when no messages are buffered.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Sends all buffered messages onto the AT-SPI2 wakeup channel. Call outside all mutexes.
    pub fn flush(self) {
        for msg in self.messages {
            drop(self.sender.try_send(msg));
        }
    }

    /// Like [`Self::flush`], stopping immediately before the next send once `cancel` is set.
    pub fn flush_until(self, cancel: &AtomicBool) {
        for msg in self.messages {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            drop(self.sender.try_send(msg));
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
        let adapter = Self {
            messages,
            id,
            state: Arc::clone(&state),
        };
        drop(adapter.messages.try_send(Message::AddAdapter {
            id,
            activation_handler: Box::new(activation_handler),
            deactivation_handler: Box::new(deactivation_handler),
            state,
        }));
        adapter
    }

    fn into_pending(&self, messages: Vec<Message>) -> Option<PendingMessages> {
        (!messages.is_empty()).then(|| PendingMessages {
            sender: self.messages.clone(),
            messages,
        })
    }

    fn flush_messages(&self, msgs: Vec<Message>) {
        if let Some(pending) = self.into_pending(msgs) {
            pending.flush();
        }
    }

    pub fn set_root_window_bounds(&mut self, outer: Rect, inner: Rect) {
        let new_bounds = WindowBounds::new(outer, inner);
        let mut state = self.state.lock().unwrap();
        match &mut *state {
            AdapterState::Inactive {
                root_window_bounds, ..
            }
            | AdapterState::Pending {
                root_window_bounds, ..
            } => *root_window_bounds = new_bounds,
            AdapterState::Active(active) => active.set_root_window_bounds(new_bounds),
        }
    }

    pub fn update_if_active(&mut self, update_factory: impl FnOnce() -> TreeUpdate) {
        let mut state = self.state.lock().unwrap();
        let queued = match &mut *state {
            AdapterState::Inactive { .. } => Vec::new(),
            AdapterState::Pending {
                is_window_focused,
                root_window_bounds,
                action_handler,
            } => {
                let update = update_factory();
                if update.tree.is_none() {
                    return;
                }
                let shared = SharedA11yTree::new(A11yTree::new(update, *is_window_focused));
                let (active, queued) = TreeAdapter::from_shared_buffered(
                    self.id,
                    get_or_init_app_context(),
                    self.messages.clone(),
                    shared,
                    *root_window_bounds,
                    Arc::clone(action_handler),
                );
                *state = AdapterState::Active(active);
                queued
            }
            AdapterState::Active(active) => active.update_deferred(update_factory()),
        };
        drop(state);
        self.flush_messages(queued);
    }

    pub fn commit_shared_full_deferred(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut A11yTree),
        apply_diff: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<PendingMessages> {
        let mut state = self.state.lock().unwrap();
        let queued = match &mut *state {
            AdapterState::Inactive { .. } => {
                drop(state);
                apply_reset(&mut shared.write());
                return None;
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
                let (active, queued) = TreeAdapter::from_shared_buffered(
                    self.id,
                    get_or_init_app_context(),
                    self.messages.clone(),
                    shared.clone(),
                    *root_window_bounds,
                    Arc::clone(action_handler),
                );
                *state = AdapterState::Active(active);
                queued
            }
            AdapterState::Active(active) => active.commit_shared_with(shared, apply_diff),
        };
        drop(state);
        self.into_pending(queued)
    }

    pub fn commit_shared_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut A11yTree),
        apply_diff: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) {
        if let Some(pending) = self.commit_shared_full_deferred(shared, apply_reset, apply_diff) {
            pending.flush();
        }
    }

    pub fn commit_shared_delta_deferred(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<PendingMessages> {
        let mut state = self.state.lock().unwrap();
        let queued = match &mut *state {
            AdapterState::Inactive { .. } | AdapterState::Pending { .. } => {
                drop(state);
                apply(&mut shared.write(), &mut NoopChangeHandler);
                return None;
            }
            AdapterState::Active(active) => active.commit_shared_with(shared, apply),
        };
        drop(state);
        self.into_pending(queued)
    }

    pub fn commit_shared_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) {
        if let Some(pending) = self.commit_shared_delta_deferred(shared, apply) {
            pending.flush();
        }
    }

    pub fn update_window_focus_state_deferred(&mut self, is_focused: bool) -> Option<PendingMessages> {
        let mut state = self.state.lock().unwrap();
        let queued = match &mut *state {
            AdapterState::Inactive {
                is_window_focused, ..
            }
            | AdapterState::Pending {
                is_window_focused, ..
            } => {
                *is_window_focused = is_focused;
                Vec::new()
            }
            AdapterState::Active(active) => active.update_window_focus_deferred(is_focused),
        };
        drop(state);
        self.into_pending(queued)
    }

    pub fn update_window_focus_state(&mut self, is_focused: bool) {
        if let Some(pending) = self.update_window_focus_state_deferred(is_focused) {
            pending.flush();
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