//! Explicit `Inactive -> Placeholder -> Active` macOS accessibility adapter state machine.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::c_void;
use std::fmt::{Debug, Formatter};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rune_core::time::{Instant, now};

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
use super::node::view_point_from_ns_point;
use super::roles::can_be_focused;

const PLACEHOLDER_ROOT_ID: NodeId = NodeId(0);

static AX_QUERY_EPOCH: OnceLock<Instant> = OnceLock::new();

thread_local! {
    static IN_INTERNAL_NOTIFICATION: Cell<u32> = const { Cell::new(0) };
}

struct InternalNotificationGuard;

impl InternalNotificationGuard {
    fn enter() -> Self {
        IN_INTERNAL_NOTIFICATION.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self
    }
}

impl Drop for InternalNotificationGuard {
    fn drop(&mut self) {
        IN_INTERNAL_NOTIFICATION.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Returns `true` while Rune is posting internal `NSAccessibility` notifications or tearing down
/// a deactivated context on this thread.
#[inline]
pub fn in_internal_notification() -> bool {
    IN_INTERNAL_NOTIFICATION.with(|depth| depth.get() != 0)
}

#[inline]
pub(crate) fn note_ax_query(slot: &AtomicU64) {
    if in_internal_notification() {
        return;
    }
    let epoch = *AX_QUERY_EPOCH.get_or_init(now);
    let ms = epoch.elapsed().as_millis().min(u128::from(u64::MAX - 1)) as u64;
    slot.store(ms + 1, Ordering::Release);
}

fn last_ax_query_elapsed(slot: &AtomicU64) -> Option<Duration> {
    let recorded = slot.load(Ordering::Acquire);
    if recorded == 0 {
        return None;
    }
    let epoch = AX_QUERY_EPOCH.get()?;
    let now_ms = epoch.elapsed().as_millis().min(u128::from(u64::MAX - 1)) as u64;
    Some(Duration::from_millis(now_ms.saturating_sub(recorded - 1)))
}

/// Detached active macOS accessibility context returned by [`Adapter::take_active_context`] so
/// callers can release any `RefCell` borrow before dropping it.
///
/// Dropping this handle posts `NSAccessibilityUIElementDestroyedNotification` for cached
/// platform nodes while suppressing internal re-entry via `IN_INTERNAL_NOTIFICATION`.
#[derive(Debug)]
pub struct DeactivatedContext(Option<Rc<Context>>);

impl DeactivatedContext {
    pub(crate) fn new(context: Rc<Context>) -> Self {
        Self(Some(context))
    }
}

impl Drop for DeactivatedContext {
    fn drop(&mut self) {
        if let Some(context) = self.0.take() {
            let _guard = InternalNotificationGuard::enter();
            drop(context);
        }
    }
}

/// Detached handle to an active or placeholder macOS accessibility [`Context`] obtained from
/// [`Adapter::begin_ax_query`].
///
/// Holding a `QueryContext` holds no `RefCell` borrow on [`Adapter`], letting callers run AppKit
/// coordinate conversion and resolve `NSAccessibility` queries without holding adapter borrows
/// across AppKit calls.
#[derive(Clone, Debug)]
pub struct QueryContext(Rc<Context>);

impl QueryContext {
    /// Resolves `-[NSView accessibilityChildren]` as a typed retained `NSArray<NSObject>`.
    pub fn view_children(&self) -> Retained<NSArray<NSObject>> {
        let tree = self.0.read_tree();
        let node = tree.root();
        let platform_nodes = if filter(&node) == FilterResult::Include {
            vec![Retained::into_super(Retained::into_super(
                self.0.get_or_create_platform_node(node.id()),
            ))]
        } else {
            node.filtered_children(filter)
                .map(|child| {
                    Retained::into_super(Retained::into_super(
                        self.0.get_or_create_platform_node(child.id()),
                    ))
                })
                .collect::<Vec<Retained<NSObject>>>()
        };
        NSArray::from_retained_slice(&platform_nodes)
    }

    /// Resolves `-[NSView accessibilityFocusedUIElement]` as a typed retained `NSObject`.
    pub fn focus(&self) -> Option<Retained<NSObject>> {
        let tree = self.0.read_tree();
        let node = tree.focus()?;
        can_be_focused(&node).then(|| {
            Retained::into_super(Retained::into_super(
                self.0.get_or_create_platform_node(node.id()),
            ))
        })
    }

    /// Resolves `-[NSView accessibilityHitTest:]` as a typed retained `NSObject`.
    ///
    /// Converts `point` through AppKit on `view` BEFORE acquiring the `SharedA11yTree` read lock.
    pub fn hit_test(&self, view: &NSView, point: NSPoint) -> Option<Retained<NSObject>> {
        let view_point = view_point_from_ns_point(view, point);
        let tree = self.0.read_tree();
        let root = tree.root();
        let root_point = root.transform().inverse() * view_point;
        let node = root.node_at_point(root_point, &filter).unwrap_or(root);
        let platform_node = self.0.get_or_create_platform_node(node.id());
        Some(Retained::into_super(Retained::into_super(platform_node)))
    }
}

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

    /// Returns `true` when the adapter is in `Placeholder` or `Active` state.
    pub fn is_active(&self) -> bool {
        !matches!(self.state, State::Inactive { .. })
    }

    /// Elapsed duration since the most recent external `NSAccessibility` query observed by this
    /// adapter, or `None` if no external query has arrived yet.
    pub fn last_ax_query_elapsed(&self) -> Option<Duration> {
        last_ax_query_elapsed(&self.last_ax_query_ms)
    }

    /// Raises queued `NSAccessibility` notifications while suppressing external AX query
    /// timestamp updates and inactive-adapter re-activation for synchronous re-entrant callbacks.
    pub fn raise_events(events: QueuedEvents) {
        let _guard = InternalNotificationGuard::enter();
        events.raise();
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
                let events = context
                    .read_tree()
                    .focus()
                    .map(|node| vec![focus_event(node.id())])
                    .unwrap_or_default();
                let prev = std::mem::replace(&mut self.state, State::Active(Rc::clone(&context)));
                let retired = match prev {
                    State::Placeholder { placeholder_context, .. } => {
                        DeactivatedContext::new(placeholder_context)
                    }
                    _ => unreachable!(),
                };
                Some(QueuedEvents::with_retired(context, events, retired))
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
                let events = context
                    .read_tree()
                    .focus()
                    .map(|node| vec![focus_event(node.id())])
                    .unwrap_or_default();
                let prev = std::mem::replace(&mut self.state, State::Active(Rc::clone(&context)));
                let retired = match prev {
                    State::Placeholder { placeholder_context, .. } => {
                        DeactivatedContext::new(placeholder_context)
                    }
                    _ => unreachable!(),
                };
                Some(QueuedEvents::with_retired(context, events, retired))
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

    /// Resets `Placeholder`/`Active -> Inactive` and returns a drop guard that tears down the
    /// detached context under `IN_INTERNAL_NOTIFICATION` once the caller drops any `RefCell`
    /// borrow.
    pub fn take_active_context(&mut self) -> Option<DeactivatedContext> {
        self.take_active_state().map(DeactivatedContext::new)
    }

    pub fn deactivate(&mut self) -> bool {
        self.take_active_context().is_some()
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

    /// Begins an external `NSAccessibility` view query, returning a detached [`QueryContext`] so
    /// callers can release any `RefCell` borrow on `self` before invoking AppKit or reading the
    /// tree. Returns `None` during an internal notification while inactive.
    pub fn begin_ax_query<H: ActivationHandler + ?Sized>(
        &mut self,
        activation_handler: &mut H,
    ) -> Option<QueryContext> {
        if in_internal_notification() && !self.is_active() {
            return None;
        }
        note_ax_query(&self.last_ax_query_ms);
        Some(QueryContext(self.get_or_init_context(activation_handler)))
    }

    pub fn view_children<H: ActivationHandler + ?Sized>(
        &mut self,
        activation_handler: &mut H,
    ) -> *mut NSArray<NSObject> {
        let query = QueryContext(self.get_or_init_context(activation_handler));
        Retained::autorelease_return(query.view_children())
    }

    pub fn focus<H: ActivationHandler + ?Sized>(
        &mut self,
        activation_handler: &mut H,
    ) -> *mut NSObject {
        let query = QueryContext(self.get_or_init_context(activation_handler));
        query
            .focus()
            .map_or_else(null_mut, Retained::autorelease_return)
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
        let query = QueryContext(self.get_or_init_context(activation_handler));
        query
            .hit_test(&view, point)
            .map_or_else(null_mut, Retained::autorelease_return)
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        let _ = self.take_active_context();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_notification_guard_nests_and_suppresses_ax_query_timestamp() {
        let slot = AtomicU64::new(0);
        assert!(!in_internal_notification());
        assert_eq!(last_ax_query_elapsed(&slot), None);

        {
            let _outer = InternalNotificationGuard::enter();
            assert!(in_internal_notification());
            {
                let _inner = InternalNotificationGuard::enter();
                assert!(in_internal_notification());
                note_ax_query(&slot);
                assert_eq!(slot.load(Ordering::Acquire), 0);
            }
            assert!(in_internal_notification());
            note_ax_query(&slot);
            assert_eq!(slot.load(Ordering::Acquire), 0);
        }

        assert!(!in_internal_notification());
        note_ax_query(&slot);
        assert_ne!(slot.load(Ordering::Acquire), 0);
        assert!(last_ax_query_elapsed(&slot).is_some());
    }

    #[test]
    fn placeholder_promotion_defers_placeholder_context_teardown() {
        // SAFETY: Test-only MainThreadMarker for constructing placeholder/active Context without AppKit calls.
        let mtm = unsafe { MainThreadMarker::new_unchecked() };
        let last_ax_query_ms = Arc::new(AtomicU64::new(0));
        let placeholder_ctx = Adapter::make_placeholder_context(
            Weak::default(),
            mtm,
            Arc::clone(&last_ax_query_ms),
        );
        let placeholder_weak = Rc::downgrade(&placeholder_ctx);
        let mut adapter = Adapter {
            state: State::Placeholder {
                placeholder_context: placeholder_ctx,
                is_view_focused: false,
                action_handler: Rc::new(ActionHandlerWrapper::new(PlaceholderActionHandler)),
            },
            is_view_focused: false,
            last_ax_query_ms,
        };

        let mut shared = SharedA11yTree::empty();
        let events = adapter
            .commit_shared_full(
                &mut shared,
                &mut |tree| {
                    *tree = A11yTree::new(
                        TreeUpdate {
                            nodes: vec![(NodeId(1), Node::new(Role::Window))],
                            tree: Some(TreeInfo::new(NodeId(1))),
                            tree_id: TreeId::ROOT,
                            focus: NodeId(1),
                            kind: UpdateKind::Full,
                        },
                        false,
                    );
                },
                &mut |_, _| {},
            )
            .expect("Placeholder -> Active promotion must always return deferred QueuedEvents");

        assert!(events.has_retired(), "QueuedEvents must carry the retired placeholder context");
        assert!(
            placeholder_weak.upgrade().is_some(),
            "placeholder Context must NOT be dropped inside commit_shared_full before RefCell borrow ends",
        );

        Adapter::raise_events(events);
        assert!(
            placeholder_weak.upgrade().is_none(),
            "placeholder Context must be dropped when raise_events finishes",
        );
    }
}