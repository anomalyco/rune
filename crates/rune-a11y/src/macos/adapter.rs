//! Explicit `Inactive -> Placeholder -> Active` macOS accessibility adapter state machine.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fmt::{Debug, Formatter};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use objc2::MainThreadMarker;
use objc2::rc::{Retained, Weak};
use objc2_app_kit::NSView;
use objc2_foundation::{NSArray, NSObject, NSPoint};

use crate::{
    A11yTree, ActionHandler, ActionRequest, ActivationHandler, BridgeChangeHandler, FilterResult,
    NoopChangeHandler, Node, NodeId, Role, SharedA11yTree, TreeId, TreeInfo, TreeUpdate,
    UpdateKind, common_filter as filter,
};

use super::context::{ActionHandlerNoMut, ActionHandlerWrapper, Context};
use super::event::{EventGenerator, QueuedEvents, focus_event};
use super::node::from_ns_point;
use super::roles::can_be_focused;

const PLACEHOLDER_ROOT_ID: NodeId = NodeId(0);

enum State {
    Inactive {
        view: Weak<NSView>,
        is_view_focused: bool,
        action_handler: Rc<dyn ActionHandlerNoMut>,
        mtm: MainThreadMarker,
    },
    Placeholder {
        placeholder_context: Rc<Context>,
        is_view_focused: bool,
        action_handler: Rc<dyn ActionHandlerNoMut>,
    },
    Active(Rc<Context>),
}

impl Debug for State {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            State::Inactive {
                view,
                is_view_focused,
                action_handler: _,
                mtm,
            } => f
                .debug_struct("Inactive")
                .field("view", view)
                .field("is_view_focused", is_view_focused)
                .field("mtm", mtm)
                .finish(),
            State::Placeholder {
                placeholder_context,
                is_view_focused,
                action_handler: _,
            } => f
                .debug_struct("Placeholder")
                .field("placeholder_context", placeholder_context)
                .field("is_view_focused", is_view_focused)
                .finish(),
            State::Active(context) => f.debug_struct("Active").field("context", context).finish(),
        }
    }
}

struct PlaceholderActionHandler;

impl ActionHandler for PlaceholderActionHandler {
    fn do_action(&mut self, _request: ActionRequest) {}
}

/// Core macOS `NSAccessibility` adapter owning the `Inactive -> Placeholder -> Active` lifecycle.
#[derive(Debug)]
pub struct Adapter {
    state: State,
    is_view_focused: bool,
    last_ax_query_ms: Arc<AtomicU64>,
}

impl Adapter {
    /// Creates a new macOS adapter on the main thread.
    ///
    /// # Safety
    ///
    /// `view` must be a valid, unreleased pointer to an `NSView`.
    pub unsafe fn new(
        view: *mut c_void,
        is_view_focused: bool,
        action_handler: impl 'static + ActionHandler,
    ) -> Self {
        // SAFETY: caller guarantees `view` is a valid, live `NSView` pointer.
        let view = unsafe { Retained::retain(view as *mut NSView) }.unwrap();
        let view = Weak::from_retained(&view);
        let mtm = MainThreadMarker::new().unwrap();
        let state = State::Inactive {
            view,
            is_view_focused,
            action_handler: Rc::new(ActionHandlerWrapper::new(action_handler)),
            mtm,
        };
        Self {
            state,
            is_view_focused,
            last_ax_query_ms: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        !matches!(self.state, State::Inactive { .. })
    }

    pub(crate) fn last_ax_query_ms(&self) -> &Arc<AtomicU64> {
        &self.last_ax_query_ms
    }

    /// Applies `update_factory()` when active (or promotes `Placeholder -> Active`).
    ///
    /// Callers must raise any returned [`QueuedEvents`] after releasing adapter borrows.
    pub fn update_if_active(
        &mut self,
        update_factory: impl FnOnce() -> TreeUpdate,
    ) -> Option<QueuedEvents> {
        match &self.state {
            State::Inactive { .. } => None,
            State::Placeholder {
                placeholder_context,
                is_view_focused,
                action_handler,
            } => {
                let tree = A11yTree::new(update_factory(), *is_view_focused);
                let context = Context::with_ax_query_tracker(
                    placeholder_context.view.clone(),
                    tree,
                    Rc::clone(action_handler),
                    placeholder_context.mtm,
                    Arc::clone(&self.last_ax_query_ms),
                );
                let result = context.read_tree().focus().map(|node| {
                    QueuedEvents::new(Rc::clone(&context), vec![focus_event(node.id())])
                });
                self.state = State::Active(context);
                result
            }
            State::Active(context) => {
                let mut event_generator = EventGenerator::new(context.clone());
                let mut tree = context.write_tree();
                tree.apply_update(update_factory(), &mut event_generator);
                Some(event_generator.into_result())
            }
        }
    }

    /// Commits a full tree build directly onto `shared`, adopting `shared` in `O(1)` on
    /// `Placeholder -> Active` or diffing in place when already `Active`.
    pub fn commit_shared_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut A11yTree),
        apply_diff: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<QueuedEvents> {
        match &self.state {
            State::Inactive { .. } => {
                apply_reset(&mut shared.write());
                None
            }
            State::Placeholder {
                placeholder_context,
                is_view_focused,
                action_handler,
            } => {
                {
                    let mut tree = shared.write();
                    apply_reset(&mut tree);
                    tree.set_host_focused(*is_view_focused);
                }
                let context = Context::with_shared_tree(
                    placeholder_context.view.clone(),
                    shared.clone(),
                    Rc::clone(action_handler),
                    placeholder_context.mtm,
                    Arc::clone(&self.last_ax_query_ms),
                );
                let result = context.read_tree().focus().map(|node| {
                    QueuedEvents::new(Rc::clone(&context), vec![focus_event(node.id())])
                });
                self.state = State::Active(context);
                result
            }
            State::Active(context) => {
                if !context.tree.ptr_eq(shared) {
                    *shared = context.tree.clone();
                }
                let mut event_generator = EventGenerator::new(context.clone());
                {
                    let mut tree = context.write_tree();
                    apply_diff(&mut tree, &mut event_generator);
                }
                Some(event_generator.into_result())
            }
        }
    }

    /// Commits an incremental, scroll-only, or focus-only transaction directly onto `shared`.
    pub fn commit_shared_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<QueuedEvents> {
        match &self.state {
            State::Inactive { .. } | State::Placeholder { .. } => {
                apply(&mut shared.write(), &mut NoopChangeHandler);
                None
            }
            State::Active(context) => {
                if !context.tree.ptr_eq(shared) {
                    *shared = context.tree.clone();
                }
                let mut event_generator = EventGenerator::new(context.clone());
                {
                    let mut tree = context.write_tree();
                    apply(&mut tree, &mut event_generator);
                }
                Some(event_generator.into_result())
            }
        }
    }

    /// Updates host window focus state and returns any focus-change notifications.
    pub fn update_view_focus_state(&mut self, is_focused: bool) -> Option<QueuedEvents> {
        self.is_view_focused = is_focused;
        match &mut self.state {
            State::Inactive { is_view_focused, .. }
            | State::Placeholder { is_view_focused, .. } => {
                *is_view_focused = is_focused;
                None
            }
            State::Active(context) => {
                let mut event_generator = EventGenerator::new(context.clone());
                let mut tree = context.write_tree();
                tree.update_host_focus(is_focused, &mut event_generator);
                Some(event_generator.into_result())
            }
        }
    }

    fn make_placeholder_context(
        view: Weak<NSView>,
        mtm: MainThreadMarker,
        last_ax_query_ms: Arc<AtomicU64>,
    ) -> Rc<Context> {
        let placeholder_update = TreeUpdate {
            nodes: vec![(PLACEHOLDER_ROOT_ID, Node::new(Role::Window))],
            tree: Some(TreeInfo::new(PLACEHOLDER_ROOT_ID)),
            tree_id: TreeId::ROOT,
            focus: PLACEHOLDER_ROOT_ID,
            kind: UpdateKind::Full,
        };
        let placeholder_tree = A11yTree::new(placeholder_update, false);
        Context::with_ax_query_tracker(
            view,
            placeholder_tree,
            Rc::new(ActionHandlerWrapper::new(PlaceholderActionHandler)),
            mtm,
            last_ax_query_ms,
        )
    }

    /// Transitions `Inactive -> Placeholder` on host-initiated activation (such as
    /// `NSApplication` `AXManualAccessibility` / `AXEnhancedUserInterface`) without invoking
    /// `ActivationHandler`.
    pub fn activate_placeholder(&mut self) -> bool {
        let (placeholder_context, is_view_focused, action_handler) = match &self.state {
            State::Inactive {
                view,
                is_view_focused,
                action_handler,
                mtm,
            } => (
                Self::make_placeholder_context(
                    view.clone(),
                    *mtm,
                    Arc::clone(&self.last_ax_query_ms),
                ),
                *is_view_focused,
                Rc::clone(action_handler),
            ),
            State::Placeholder { .. } | State::Active(_) => return false,
        };
        self.state = State::Placeholder {
            placeholder_context,
            is_view_focused,
            action_handler,
        };
        true
    }

    /// Resets `Placeholder`/`Active -> Inactive` and returns the previous [`Context`] so callers
    /// can drop it outside any `RefCell` borrow.
    pub(crate) fn take_active_state(&mut self) -> Option<Rc<Context>> {
        let (view, action_handler, mtm) = match &self.state {
            State::Inactive { .. } => return None,
            State::Placeholder {
                placeholder_context,
                action_handler,
                ..
            } => (
                placeholder_context.view.clone(),
                Rc::clone(action_handler),
                placeholder_context.mtm,
            ),
            State::Active(context) => (
                context.view.clone(),
                Rc::clone(&context.action_handler),
                context.mtm,
            ),
        };
        let prev = std::mem::replace(
            &mut self.state,
            State::Inactive {
                view,
                is_view_focused: self.is_view_focused,
                action_handler,
                mtm,
            },
        );
        match prev {
            State::Active(context) => Some(context),
            State::Placeholder { placeholder_context, .. } => Some(placeholder_context),
            State::Inactive { .. } => None,
        }
    }

    pub fn deactivate(&mut self) -> bool {
        self.take_active_state().is_some()
    }

    fn get_or_init_context<H: ActivationHandler + ?Sized>(
        &mut self,
        activation_handler: &mut H,
    ) -> Rc<Context> {
        match &self.state {
            State::Inactive {
                view,
                is_view_focused,
                action_handler,
                mtm,
            } => match activation_handler.request_initial_tree() {
                Some(initial_state) => {
                    let tree = A11yTree::new(initial_state, *is_view_focused);
                    let context = Context::with_ax_query_tracker(
                        view.clone(),
                        tree,
                        Rc::clone(action_handler),
                        *mtm,
                        Arc::clone(&self.last_ax_query_ms),
                    );
                    let result = Rc::clone(&context);
                    self.state = State::Active(context);
                    result
                }
                None => {
                    let placeholder_context = Self::make_placeholder_context(
                        view.clone(),
                        *mtm,
                        Arc::clone(&self.last_ax_query_ms),
                    );
                    let result = Rc::clone(&placeholder_context);
                    self.state = State::Placeholder {
                        placeholder_context,
                        is_view_focused: *is_view_focused,
                        action_handler: Rc::clone(action_handler),
                    };
                    result
                }
            },
            State::Placeholder { placeholder_context, .. } => Rc::clone(placeholder_context),
            State::Active(context) => Rc::clone(context),
        }
    }

    pub fn view_children<H: ActivationHandler + ?Sized>(
        &mut self,
        activation_handler: &mut H,
    ) -> *mut NSArray<NSObject> {
        let context = self.get_or_init_context(activation_handler);
        let tree = context.read_tree();
        let node = tree.root();
        let platform_nodes = if filter(&node) == FilterResult::Include {
            vec![Retained::into_super(Retained::into_super(
                context.get_or_create_platform_node(node.id()),
            ))]
        } else {
            node.filtered_children(filter)
                .map(|child| {
                    Retained::into_super(Retained::into_super(
                        context.get_or_create_platform_node(child.id()),
                    ))
                })
                .collect::<Vec<Retained<NSObject>>>()
        };
        let array = NSArray::from_retained_slice(&platform_nodes);
        Retained::autorelease_return(array)
    }

    pub fn focus<H: ActivationHandler + ?Sized>(
        &mut self,
        activation_handler: &mut H,
    ) -> *mut NSObject {
        let context = self.get_or_init_context(activation_handler);
        let tree = context.read_tree();
        if let Some(node) = tree.focus()
            && can_be_focused(&node)
        {
            return Retained::autorelease_return(context.get_or_create_platform_node(node.id()))
                as *mut _;
        }
        null_mut()
    }

    fn weak_view(&self) -> &Weak<NSView> {
        match &self.state {
            State::Inactive { view, .. } => view,
            State::Placeholder { placeholder_context, .. } => &placeholder_context.view,
            State::Active(context) => &context.view,
        }
    }

    pub fn hit_test<H: ActivationHandler + ?Sized>(
        &mut self,
        point: NSPoint,
        activation_handler: &mut H,
    ) -> *mut NSObject {
        let Some(view) = self.weak_view().load() else {
            return null_mut();
        };
        let context = self.get_or_init_context(activation_handler);
        let tree = context.read_tree();
        let root = tree.root();
        let point = from_ns_point(&view, &root, point);
        let node = root.node_at_point(point, &filter).unwrap_or(root);
        Retained::autorelease_return(context.get_or_create_platform_node(node.id())) as *mut _
    }
}