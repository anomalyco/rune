//! Windows UI Automation [`Adapter`] lifecycle state machine (`Inactive` -> `Placeholder` ->
//! `Active`), `WM_GETOBJECT` handling, idle deactivation, drop teardown, and [`QueuedEvents`].

use std::fmt::{Debug, Formatter};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rune_core::com::{ComPtr, HResult};
use rune_core::time::{Instant, now};
use rune_win32::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::Variant::VARIANT,
    UI::{
        Accessibility::{
            AutomationIdentifierType_Property, ControlType_Property_GUID, StructureChangeType,
            UIA_EVENT_ID, UIA_PROPERTY_ID, UiaClientsAreListening, UiaDisconnectProvider,
            UiaLookupId, UiaRaiseAutomationEvent, UiaRaiseAutomationPropertyChangedEvent,
            UiaRaiseStructureChangedEvent, UiaReturnRawElementProvider, UiaRootObjectId,
        },
        WindowsAndMessaging::{IsWindow, OBJID_CLIENT},
    },
};

use crate::{
    A11yTree, ActionHandler, ActionRequest, ActivationHandler, BridgeChangeHandler,
    NoopChangeHandler, Node, NodeId, Role, SharedA11yTree, TreeId, TreeInfo, TreeUpdate,
    UpdateKind,
};

use super::changes::{
    AdapterChangeHandler, UiaRaiseNotificationEventFn, focus_event, raise_notification_with,
    resolve_uia_raise_notification_event,
};
use super::com::IRawElementProviderSimple;
use super::commit::CommitHandle;
use super::context::{
    ActionBatchHandler, ActionHandlerNoMut, ActionHandlerWrapper, Context, PartialScrollOffset,
    ReactivateHandler, ScrollOffsetHandler, UiaRaiseGuard, WindowHandle, in_uia_raise,
};
use super::node::{PlatformNodeHandle, RUNTIME_ID_SIZE};
use super::util::QueuedEvent;

/// Shortened idle-deactivation grace for bare root-only `WM_GETOBJECT` probes (Windows Shell,
/// Taskbar, Snap Assist, PowerToys) that never traversed children, hit-tested, inspected
/// non-root nodes, or invoked actions/patterns.
pub(crate) const PROBE_DEACTIVATE_GRACE: Duration = Duration::from_secs(2);

const PLACEHOLDER_ROOT_ID: NodeId = NodeId(0);

struct ActivationHandlerRef<'a, H: ?Sized>(&'a mut H);
impl<H: ActivationHandler + ?Sized> ActivationHandler for ActivationHandlerRef<'_, H> {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> { self.0.request_initial_tree() }
}

enum State {
    Inactive {
        hwnd: WindowHandle,
        is_window_focused: bool,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
    },
    Placeholder {
        context: Arc<Context>,
        activated_at: Instant,
    },
    Active {
        context: Arc<Context>,
        activated_at: Instant,
    },
}

impl Debug for State {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            State::Inactive {
                hwnd,
                is_window_focused,
                action_handler: _,
            } => f
                .debug_struct("Inactive")
                .field("hwnd", hwnd)
                .field("is_window_focused", is_window_focused)
                .field("action_handler", &"ActionHandler")
                .finish(),
            State::Placeholder { context, .. } => {
                f.debug_tuple("Placeholder").field(context).finish()
            }
            State::Active { context, .. } => f.debug_tuple("Active").field(context).finish(),
        }
    }
}

/// Windows UI Automation provider adapter for a single Win32 `HWND`.
#[derive(Debug)]
pub struct Adapter {
    state: State,
    context_gen: u64,
    scroll_offset_handler: Option<ScrollOffsetHandler>,
    action_batch_handler: Option<ActionBatchHandler>,
    reactivate_handler: Option<ReactivateHandler>,
    text_pattern_handler: Option<ReactivateHandler>,
}

impl Adapter {
    /// Query-silence duration before a traversed adapter without an active OS screen reader
    /// (`SPI_GETSCREENREADER == FALSE`) enters `Dormant`.
    pub const DORMANT_QUERY_SILENCE: Duration = Duration::from_secs(15);

    /// Creates a new Windows platform adapter.
    ///
    /// Must be called before handling `WM_GETOBJECT` so UI Automation initializes ahead of any
    /// nested `WM_GETOBJECT` query.
    pub fn new(
        hwnd: HWND,
        is_window_focused: bool,
        action_handler: impl 'static + ActionHandler + Send,
    ) -> Self {
        Self::with_wrapped_action_handler(
            hwnd,
            is_window_focused,
            Arc::new(ActionHandlerWrapper::new(action_handler)),
        )
    }

    pub(crate) fn with_wrapped_action_handler(
        hwnd: HWND,
        is_window_focused: bool,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
    ) -> Self {
        init_uia();

        let state = State::Inactive {
            hwnd: hwnd.into(),
            is_window_focused,
            action_handler,
        };
        Self {
            state,
            context_gen: 0,
            scroll_offset_handler: None,
            action_batch_handler: None,
            reactivate_handler: None,
            text_pattern_handler: None,
        }
    }

    /// Installs a per-axis scroll-offset handler for `IScrollProvider::SetScrollPercent` calls
    /// carrying `UIA_ScrollPatternNoScroll` (`-1.0`) on one axis, so the host runtime leaves the
    /// untouched axis at its live offset instead of writing back a stale snapshot coordinate.
    pub fn with_scroll_offset_handler(
        mut self,
        handler: impl Fn(PartialScrollOffset) + Send + Sync + 'static,
    ) -> Self {
        self.scroll_offset_handler = Some(ScrollOffsetHandler::new(handler));
        self
    }

    /// Installs a batch action handler for multi-action UIA calls (such as two-axis
    /// `IScrollProvider::Scroll`) so all generated `ActionRequest`s are enqueued atomically
    /// before waking the host thread.
    pub fn with_action_batch_handler(
        mut self,
        handler: impl Fn(Vec<ActionRequest>) + Send + Sync + 'static,
    ) -> Self {
        self.action_batch_handler = Some(ActionBatchHandler::new(handler));
        self
    }

    /// Installs a wake callback invoked when an external UIA query atomically flips a dormant
    /// context back to active (`true -> false`) so the host publishes a fresh snapshot.
    pub fn with_reactivate_handler(mut self, handler: impl Fn() + Send + Sync + 'static) -> Self {
        self.reactivate_handler = Some(ReactivateHandler::new(handler));
        self
    }

    /// Installs a wake callback invoked when an external `TextPattern` / `TextChildPattern` query
    /// latches lazy static `Role::TextRun` expansion (reset on `Dormant` or deactivation).
    pub fn with_text_pattern_handler(mut self, handler: impl Fn() + Send + Sync + 'static) -> Self {
        self.text_pattern_handler = Some(ReactivateHandler::new(handler));
        self
    }

    /// Runs `f` inside the thread-local `IN_UIA_RAISE` guard so self-triggered re-entrant queries
    /// during host `NotifyWinEvent` calls never renew query recency or wake a dormant context.
    pub fn with_uia_raise_guard<R>(f: impl FnOnce() -> R) -> R {
        let _guard = UiaRaiseGuard::enter();
        f()
    }

    /// Returns whether this thread is currently inside [`Self::with_uia_raise_guard`].
    #[inline]
    pub fn in_uia_raise() -> bool { in_uia_raise() }

    /// Monotonic generation incremented on every context activation or deactivation.
    #[inline]
    pub fn context_generation(&self) -> u64 { self.context_gen }

    /// Returns `true` when `lparam` targets UI Automation, `OBJID_CLIENT`, or a positive ID.
    #[inline]
    pub fn is_wm_getobject_target(lparam: LPARAM) -> bool { let o = normalize_objid(lparam); o >= 0 || o == UiaRootObjectId || o == OBJID_CLIENT }

    #[inline]
    fn context(&self) -> Option<&Arc<Context>> {
        match &self.state {
            State::Inactive { .. } => None,
            State::Placeholder { context, .. } | State::Active { context, .. } => Some(context),
        }
    }

    /// Applies a tree update if the adapter is `Placeholder` or `Active`, returning any UIA
    /// events to raise outside locks via [`QueuedEvents::raise`].
    #[inline]
    pub fn update_if_active(&mut self, update_factory: impl FnOnce() -> TreeUpdate) -> Option<QueuedEvents> {
        let mut factory = Some(update_factory);
        self.update_if_active_inner(&mut || factory.take().unwrap()())
    }

    #[inline(never)]
    fn update_if_active_inner(&mut self, update_factory: &mut dyn FnMut() -> TreeUpdate) -> Option<QueuedEvents> {
        if self.context()?.is_dormant() { return None; }
        let update = update_factory();
        match &self.state {
            State::Inactive { .. } => None,
            State::Placeholder { context, activated_at } => {
                update.tree.as_ref()?;
                let activated_at = *activated_at;
                let is_window_focused = context.read_tree().is_host_focused();
                let tree = A11yTree::new(update, is_window_focused);
                context.with_write_tree_full(true, |t| {
                    *t = tree;
                    context.clear_pending_scroll_offsets();
                    context.root_id.store(t.root_id().0, Ordering::Release);
                    context.is_placeholder.store(false, Ordering::SeqCst);
                });
                let result = context.read_tree().focus()
                    .filter(|node| !super::document::should_suppress_focus_event(None, node))
                    .and_then(|node| focus_event(context, node.id()))
                    .map(|ev| QueuedEvents(vec![ev]));
                self.state = State::Active { context: Arc::clone(context), activated_at };
                result
            }
            State::Active { context, .. } => {
                let full = update.tree.is_some() || update.kind == UpdateKind::Full;
                let mut handler = AdapterChangeHandler::new(context);
                context.with_write_tree_full(full, |tree| {
                    tree.apply_update(update, &mut handler);
                    context.clear_pending_scroll_offsets();
                    handler.finish(tree);
                });
                Some(QueuedEvents(handler.queue))
            }
        }
    }

    /// Clones a short-lived [`CommitHandle`] for committing outside an outer adapter mutex.
    pub fn take_commit_handle(&self) -> Option<CommitHandle> {
        match &self.state {
            State::Inactive { .. } => None,
            State::Placeholder { context, .. } => Some(CommitHandle::new(Arc::clone(context), true)),
            State::Active { context, .. } => Some(CommitHandle::new(Arc::clone(context), false)),
        }
    }

    /// Completes `Placeholder -> Active` after [`CommitHandle::commit_shared_full`] promoted it.
    pub fn finish_placeholder_promotion(&mut self, handle: &CommitHandle) {
        if let State::Placeholder { context, activated_at } = &self.state
            && Arc::ptr_eq(context, handle.context())
        {
            self.state = State::Active { context: Arc::clone(context), activated_at: *activated_at };
        }
    }

    /// Updates `is_window_focused` when `Inactive`, returning `true` if handled.
    pub fn set_inactive_window_focus_state(&mut self, is_focused: bool) -> bool {
        let State::Inactive { is_window_focused, .. } = &mut self.state else { return false };
        *is_window_focused = is_focused;
        true
    }

    /// Marks any active context disconnected without blocking on `UiaDisconnectProvider`.
    pub fn mark_disconnected_for_shutdown(&self) {
        if let Some(context) = self.context() { context.mark_disconnected(); }
    }

    /// Commits a full tree build directly onto the shared [`A11yTree`], binding `*shared` to
    /// the live COM `Context`'s `SharedA11yTree` on `Placeholder -> Active`.
    pub fn commit_shared_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut A11yTree),
        apply_diff: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<QueuedEvents> {
        let Some(mut handle) = self.take_commit_handle() else {
            apply_reset(&mut shared.write());
            return None;
        };
        let (events, promoted) = handle.commit_shared_full(shared, apply_reset, apply_diff);
        if promoted {
            self.finish_placeholder_promotion(&handle);
        }
        events
    }

    /// Commits an incremental, scroll-only, or focus-only transaction directly onto `shared`.
    /// Refuses to feed an incremental delta into a `Placeholder` COM context.
    pub fn commit_shared_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<QueuedEvents> {
        let Some(mut handle) = self.take_commit_handle() else {
            apply(&mut shared.write(), &mut NoopChangeHandler);
            return None;
        };
        handle.commit_shared_delta(shared, apply)
    }

    /// Updates the tree state based on whether the host window holds keyboard focus.
    pub fn update_window_focus_state(&mut self, is_focused: bool) -> Option<QueuedEvents> {
        if self.set_inactive_window_focus_state(is_focused) {
            return None;
        }
        self.take_commit_handle()?.update_window_focus_state(is_focused)
    }

    /// Handles `WM_GETOBJECT`, lazily activating the accessibility tree via `activation_handler`.
    ///
    /// Returns a deferred `Into<LRESULT>` so callers can release any borrow guarding `self`
    /// before calling `UiaReturnRawElementProvider`, which may re-enter `WM_GETOBJECT`.
    #[inline]
    pub fn handle_wm_getobject<H: ActivationHandler + ?Sized>(
        &mut self,
        wparam: WPARAM,
        lparam: LPARAM,
        activation_handler: &mut H,
    ) -> Option<impl Into<LRESULT> + use<H>> {
        self.handle_wm_getobject_inner(wparam, lparam, &mut ActivationHandlerRef(activation_handler))
    }

    #[inline(never)]
    fn handle_wm_getobject_inner(
        &mut self,
        wparam: WPARAM,
        lparam: LPARAM,
        activation_handler: &mut dyn ActivationHandler,
    ) -> Option<WmGetObjectResult> {
        if !Self::is_wm_getobject_target(lparam) { return None; }

        let now = now();
        let (hwnd, platform_node) = match &mut self.state {
            State::Inactive { hwnd, is_window_focused, action_handler } => {
                let hwnd = *hwnd;
                let (update, is_placeholder) = match activation_handler.request_initial_tree() {
                    Some(initial_state) => (initial_state, false),
                    None => (
                        TreeUpdate {
                            nodes: vec![(PLACEHOLDER_ROOT_ID, Node::new(Role::Window))],
                            tree: Some(TreeInfo::new(PLACEHOLDER_ROOT_ID)),
                            tree_id: TreeId::ROOT,
                            focus: PLACEHOLDER_ROOT_ID,
                            kind: UpdateKind::Full,
                        },
                        true,
                    ),
                };
                let context = Context::new_with_all_handlers(
                    hwnd,
                    A11yTree::new(update, *is_window_focused),
                    Arc::clone(action_handler),
                    self.scroll_offset_handler.clone(),
                    self.action_batch_handler.clone(),
                    self.reactivate_handler.clone(),
                    self.text_pattern_handler.clone(),
                    is_placeholder,
                );
                context.note_uia_query();
                let (platform_node, next_state) = if is_placeholder {
                    (context.get_or_create_placeholder_root().ok()?, State::Placeholder { context, activated_at: now })
                } else {
                    let node_id = context.read_tree().root_id();
                    (context.get_or_create_platform_node(node_id).ok()?, State::Active { context, activated_at: now })
                };
                self.state = next_state;
                self.context_gen = self.context_gen.wrapping_add(1);
                (hwnd, platform_node)
            }
            State::Placeholder { context, activated_at }
            | State::Active { context, activated_at } => {
                let woke = context.note_uia_query();
                if !in_uia_raise() && !context.is_dormant() {
                    *activated_at = now;
                }
                if woke && self.reactivate_handler.is_none() {
                    let _ = activation_handler.request_initial_tree();
                }
                let node = if context.is_placeholder.load(Ordering::SeqCst) {
                    context.get_or_create_placeholder_root().ok()?
                } else {
                    // Atomic read avoids blocking `WM_GETOBJECT` on an in-flight worker commit.
                    context.get_or_create_platform_node(context.root_id()).ok()?
                };
                (context.hwnd, node)
            }
        };
        Some(WmGetObjectResult { hwnd, wparam, lparam, el: platform_node.into_simple() })
    }

    /// Returns whether this adapter currently holds a `Placeholder` or `Active` UIA tree context.
    pub fn is_active(&self) -> bool {
        !matches!(self.state, State::Inactive { .. })
    }

    /// Returns whether this adapter is waiting for a full initial tree (`State::Placeholder`).
    pub fn is_placeholder(&self) -> bool {
        matches!(self.state, State::Placeholder { .. })
    }

    /// Returns whether a UIA client has traversed children, hit-tested, inspected non-root nodes,
    /// or invoked actions/patterns on the active UIA context.
    pub fn has_tree_traversed(&self) -> bool {
        self.context().is_some_and(|c| c.has_tree_traversed())
    }

    /// Returns whether the live UIA context is in query-silence dormancy (`Dormant`).
    pub fn is_dormant(&self) -> bool { self.context().is_some_and(|c| c.is_dormant()) }

    /// Returns whether an active external `TextPattern` query requested static `Role::TextRun`s.
    pub fn is_text_pattern_requested(&self) -> bool { self.context().is_some_and(|c| c.is_text_pattern_requested()) }

    /// Elapsed monotonic time since the most recent external UIA query on this adapter's context.
    pub fn last_uia_query_elapsed(&self) -> Option<Duration> {
        self.context()?.last_uia_query_elapsed()
    }

    /// Deterministic seam returning elapsed time since the most recent external UIA query at `at`.
    #[doc(hidden)]
    pub fn last_uia_query_elapsed_at(&self, at: Instant) -> Option<Duration> {
        self.context()?.last_uia_query_elapsed_at(at)
    }

    /// Wakes a dormant context without invoking `reactivate_handler`; returns `true` if woken.
    pub fn wake_from_dormant(&self) -> bool { self.context().is_some_and(|c| c.wake_from_dormant()) }

    /// Checks dormancy eligibility at `now` and invokes `commit` with an atomic latch closure so
    /// the host can hold its inbox lock while flipping `dormant = true`. Returns `Ok(true)` on
    /// transition, `Ok(false)` when ineligible, or `Err(remaining)` to re-arm after recent queries.
    pub fn try_enter_dormant_at(
        &self,
        now: Instant,
        screen_reader_active: bool,
        min_silence: Duration,
        commit: impl FnOnce(&mut dyn FnMut() -> bool),
    ) -> Result<bool, Duration> {
        match &self.state {
            State::Placeholder { context, activated_at }
            | State::Active { context, activated_at } => {
                context.try_enter_dormant_at(now, *activated_at, screen_reader_active, min_silence, commit)
            }
            State::Inactive { .. } => Ok(false),
        }
    }

    /// Deterministic test seam marking the active UIA context as traversed without requiring a
    /// real Win32 `HWND` for `UiaReturnRawElementProvider`.
    #[doc(hidden)] pub fn mark_tree_traversed_for_test(&self) { if let Some(c) = self.context() { c.mark_tree_traversed(); } }

    /// Deterministic test seam recording an incoming UIA query on the active context.
    #[doc(hidden)] pub fn note_uia_query_for_test(&self) -> bool { self.context().is_some_and(|c| c.note_uia_query()) }

    /// Deterministic test seam simulating a `GetPatternProvider` query on `node_id`.
    #[doc(hidden)] pub fn query_pattern_for_test(&self, node_id: NodeId, pattern_id: i32) -> bool { self.context().is_some_and(|c| c.query_pattern_for_test(node_id, pattern_id)) }

    /// Deterministic test seam simulating an external COM action on the active context.
    #[doc(hidden)] pub fn submit_action_for_test(&self, request: ActionRequest) -> bool { self.context().is_some_and(|c| c.submit_action_for_test(request)) }

    /// Returns the number of cached COM `PlatformNode`s currently held by this adapter.
    #[doc(hidden)] pub fn cached_platform_node_count(&self) -> usize { self.context().map_or(0, |c| c.platform_node_count()) }

    /// Queries UI Automation's process-wide client-listener flag. Call strictly outside any lock.
    pub fn uia_clients_are_listening() -> bool {
        // SAFETY: queries UI Automation's process-wide client-listener flag; takes no arguments.
        unsafe { UiaClientsAreListening() != 0 }
    }

    /// Whether at least `min_idle` has elapsed since activation (probe [`Self::uia_clients_are_listening`]
    /// outside the mutex before calling [`Self::try_deactivate_idle_at`]).
    #[inline]
    pub fn is_idle_elapsed(&self, at: Instant, min_idle: Duration) -> bool {
        match &self.state {
            State::Placeholder { activated_at, .. } | State::Active { activated_at, .. } => {
                at.saturating_duration_since(*activated_at) >= min_idle
            }
            State::Inactive { .. } => false,
        }
    }

    /// Resets to `Inactive` when idle with no live UIA clients or external COM references,
    /// returning a deferred closure that calls `UiaDisconnectProvider` outside all locks.
    pub fn try_deactivate_idle(&mut self, min_idle: Duration) -> Option<impl FnOnce() + use<>> {
        let nodes = self.take_idle_nodes(now(), min_idle, None)?;
        Some(move || {
            for node in nodes {
                disconnect_platform_node(node);
            }
        })
    }

    /// Deterministic seam for headless tests (avoids wall-clock sleeps and host UIA client state).
    #[doc(hidden)]
    pub fn try_deactivate_idle_at(
        &mut self,
        now: Instant,
        min_idle: Duration,
        clients_listening: bool,
    ) -> Option<impl FnOnce() + use<>> {
        let nodes = self.take_idle_nodes(now, min_idle, Some(clients_listening))?;
        Some(move || {
            for node in nodes {
                disconnect_platform_node(node);
            }
        })
    }

    #[inline(never)]
    fn take_idle_nodes(
        &mut self,
        now: Instant,
        min_idle: Duration,
        clients_listening: Option<bool>,
    ) -> Option<Vec<PlatformNodeHandle>> {
        let (State::Placeholder {
            context,
            activated_at,
        }
        | State::Active {
            context,
            activated_at,
        }) = &self.state
        else {
            return None;
        };
        let elapsed = now.saturating_duration_since(*activated_at);
        let nodes = if !context.has_tree_traversed() {
            if elapsed < min_idle.min(PROBE_DEACTIVATE_GRACE) {
                return None;
            }
            match context.try_take_if_unreferenced_when(false) {
                Some(nodes) => nodes,
                None => {
                    // Abort unless a concurrent AT traversal flipped `tree_traversed` to `true`
                    // before disconnect committed; if it did, fall through to the full `min_idle`
                    // + `UiaClientsAreListening()` path.
                    if !context.has_tree_traversed() || elapsed < min_idle || clients_listening.unwrap_or_else(Self::uia_clients_are_listening) {
                        return None;
                    }
                    context.try_take_if_unreferenced()?
                }
            }
        } else {
            if elapsed < min_idle || clients_listening.unwrap_or_else(Self::uia_clients_are_listening) {
                return None;
            }
            context.try_take_if_unreferenced()?
        };
        let hwnd = context.hwnd;
        let is_window_focused = context.read_tree().is_host_focused();
        let action_handler = Arc::clone(&context.action_handler);
        self.state = State::Inactive { hwnd, is_window_focused, action_handler };
        self.context_gen = self.context_gen.wrapping_add(1);
        Some(nodes)
    }
}

fn disconnect_platform_node(node: PlatformNodeHandle) {
    let _guard = UiaRaiseGuard::enter();
    let el = node.into_simple();
    // SAFETY: `el` is a live COM `IRawElementProviderSimple` backed by `PlatformNodeCom`, and no
    // `Context` mutex or tree lock is held while UI Automation disconnects it.
    let _ = unsafe { UiaDisconnectProvider(el.as_raw()) };
}

impl Drop for Adapter {
    fn drop(&mut self) {
        let _guard = UiaRaiseGuard::enter();
        let (State::Placeholder { context, .. } | State::Active { context, .. }) = &self.state
        else {
            return;
        };
        // Atomically quiesce the cache under its mutex so no concurrent MTA thread can insert
        // a new `PlatformNode` or placeholder root after teardown drains it.
        let providers = context.disconnect_and_take_all_providers();
        // SAFETY: `IsWindow` accepts any handle; `UiaReturnRawElementProvider` with a null
        // provider is only called while the HWND is still live, on the window's owning thread,
        // with no adapter, context, or tree lock held.
        unsafe {
            if IsWindow(context.hwnd.0) != 0 {
                let _ = UiaReturnRawElementProvider(context.hwnd.0, 0, 0, ptr::null_mut());
            }
        }
        for node in providers {
            disconnect_platform_node(node);
        }
    }
}

pub(crate) fn init_uia() {
    // SAFETY: `UiaLookupId` cheaply initializes UI Automation before any `WM_GETOBJECT` arrives.
    unsafe {
        UiaLookupId(
            AutomationIdentifierType_Property,
            &ControlType_Property_GUID,
        )
    };
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn normalize_objid(lparam: LPARAM) -> i32 {
    (lparam & 0xFFFF_FFFF) as _
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn normalize_objid(lparam: LPARAM) -> i32 {
    lparam as _
}

struct WmGetObjectResult {
    hwnd: WindowHandle,
    wparam: WPARAM,
    lparam: LPARAM,
    el: ComPtr<IRawElementProviderSimple>,
}

impl From<WmGetObjectResult> for LRESULT {
    fn from(this: WmGetObjectResult) -> Self {
        // SAFETY: `this.hwnd` is the window receiving `WM_GETOBJECT` and `this.el` is a live COM
        // `IRawElementProviderSimple` backed by `PlatformNodeCom`.
        unsafe {
            UiaReturnRawElementProvider(this.hwnd.0, this.wparam, this.lparam, this.el.as_raw())
        }
    }
}

/// UI Automation events generated by a tree update.
#[must_use = "events must be explicitly raised"]
pub struct QueuedEvents(Vec<QueuedEvent>);

impl QueuedEvents {
    #[inline]
    pub(super) fn from_queue(events: Vec<QueuedEvent>) -> Self {
        Self(events)
    }

    #[cfg(test)]
    pub(crate) fn from_events(events: Vec<QueuedEvent>) -> Self {
        Self(events)
    }

    /// Raises all queued events synchronously on the calling thread outside locks.
    ///
    /// Non-fatal `HRESULT` failures (such as a closing `HWND`, removed node, or
    /// `RPC_E_DISCONNECTED`) are discarded so one failing event never panics across `WndProc`
    /// or drops subsequent events in the batch.
    pub fn raise(self) {
        self.raise_inner(None);
    }

    /// Like [`Self::raise`], stopping immediately before the next UIA call once `cancel` is set.
    pub fn raise_until(self, cancel: &AtomicBool) {
        if cancel.load(Ordering::Acquire) {
            return;
        }
        self.raise_inner(Some(cancel));
    }

    fn raise_inner(self, cancel: Option<&AtomicBool>) {
        fn on_event(element: &ComPtr<IRawElementProviderSimple>, event_id: UIA_EVENT_ID) -> HResult {
            // SAFETY: `element` is a live `IRawElementProviderSimple`.
            HResult(unsafe { UiaRaiseAutomationEvent(element.as_raw(), event_id) })
        }
        fn on_prop(element: &ComPtr<IRawElementProviderSimple>, property_id: UIA_PROPERTY_ID, old_value: VARIANT, new_value: VARIANT) -> HResult {
            // SAFETY: `element` is a live `IRawElementProviderSimple` and both `Variant`s
            // remain owned and cleared on drop after the synchronous call borrows them.
            HResult(unsafe { UiaRaiseAutomationPropertyChangedEvent(element.as_raw(), property_id, old_value, new_value) })
        }
        fn on_structure(element: &ComPtr<IRawElementProviderSimple>, change_type: StructureChangeType, mut runtime_id: Option<[i32; RUNTIME_ID_SIZE]>) -> HResult {
            let (id_ptr, id_len) = match &mut runtime_id {
                Some(ids) => (ids.as_mut_ptr(), ids.len() as i32),
                None => (ptr::null_mut(), 0),
            };
            // SAFETY: `element` is a live `IRawElementProviderSimple`; `id_ptr` is null with
            // `id_len == 0` or points to `id_len` valid `i32`s for this synchronous FFI call.
            HResult(unsafe { UiaRaiseStructureChangedEvent(element.as_raw(), change_type, id_ptr, id_len) })
        }
        self.raise_with_cancel(cancel, &mut on_event, &mut on_prop, resolve_uia_raise_notification_event(), &mut on_structure);
    }

    #[cfg(test)]
    pub(crate) fn raise_with(
        self,
        mut raise_event: impl FnMut(&ComPtr<IRawElementProviderSimple>, UIA_EVENT_ID) -> HResult,
        mut raise_property_changed: impl FnMut(
            &ComPtr<IRawElementProviderSimple>,
            UIA_PROPERTY_ID,
            VARIANT,
            VARIANT,
        ) -> HResult,
        raise_notification: Option<UiaRaiseNotificationEventFn>,
        mut raise_structure_changed: impl FnMut(
            &ComPtr<IRawElementProviderSimple>,
            StructureChangeType,
            Option<[i32; RUNTIME_ID_SIZE]>,
        ) -> HResult,
    ) {
        self.raise_with_cancel(
            None,
            &mut raise_event,
            &mut raise_property_changed,
            raise_notification,
            &mut raise_structure_changed,
        );
    }

    #[inline(never)]
    fn raise_with_cancel(
        self,
        cancel: Option<&AtomicBool>,
        raise_event: &mut dyn FnMut(&ComPtr<IRawElementProviderSimple>, UIA_EVENT_ID) -> HResult,
        raise_property_changed: &mut dyn FnMut(
            &ComPtr<IRawElementProviderSimple>,
            UIA_PROPERTY_ID,
            VARIANT,
            VARIANT,
        ) -> HResult,
        raise_notification: Option<UiaRaiseNotificationEventFn>,
        raise_structure_changed: &mut dyn FnMut(
            &ComPtr<IRawElementProviderSimple>,
            StructureChangeType,
            Option<[i32; RUNTIME_ID_SIZE]>,
        ) -> HResult,
    ) {
        let _guard = UiaRaiseGuard::enter();
        for event in self.0 {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                break;
            }
            match event {
                QueuedEvent::Simple { element, event_id } => {
                    let _ = raise_event(&element, event_id);
                }
                QueuedEvent::PropertyChanged {
                    element,
                    property_id,
                    old_value,
                    new_value,
                } => {
                    let _ = raise_property_changed(
                        &element,
                        property_id,
                        *old_value.as_raw(),
                        *new_value.as_raw(),
                    );
                }
                QueuedEvent::Notification {
                    element,
                    kind,
                    processing,
                    display_string,
                    activity_id,
                } => {
                    raise_notification_with(
                        &element,
                        kind,
                        processing,
                        &display_string,
                        &activity_id,
                        raise_notification,
                        || cancel.is_some_and(|c| c.load(Ordering::Acquire)),
                        |el, event_id| raise_event(el, event_id).ok(),
                    )
                    .ok();
                }
                QueuedEvent::StructureChanged {
                    element,
                    change_type,
                    runtime_id,
                } => match raise_structure_changed(&element, change_type, runtime_id).ok() {
                    Ok(()) | Err(_) => {}
                },
            }
        }
    }
}

// SAFETY: `QueuedEvents` only holds free-threaded UIA provider COM interfaces (`PlatformNodeCom`)
// and owned `Variant`/`BStr` values, safe to move across threads before `raise`.
unsafe impl Send for QueuedEvents {}