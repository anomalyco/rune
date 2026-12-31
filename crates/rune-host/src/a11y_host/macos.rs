//! NSAccessibility for a window: `RuneView` natively delegates `accessibilityChildren`,
//! `accessibilityFocusedUIElement`, `accessibilityHitTest:`, and `isAccessibilityElement`
//! through `MacosA11yViewHandler`, and `NSApplication` observes `AXManualAccessibility` and
//! `AXEnhancedUserInterface` for lazy accessibility activation.

#[doc(hidden)] pub mod state;

#[cfg(all(feature = "accessibility", target_os = "macos"))]
#[doc(hidden)] pub mod app;

#[cfg(all(feature = "accessibility", target_os = "macos"))]
#[doc(hidden)] pub fn install_app_accessibility() {
    app::install();
}

/// Whether macOS reports an active system assistive client (`NSWorkspace` VoiceOver or Switch
/// Control) or already-active app-level `AXManualAccessibility` / `AXEnhancedUserInterface`.
#[cfg(all(feature = "accessibility", target_os = "macos"))]
#[doc(hidden)] pub fn assistive_client_active() -> bool {
    app::workspace_at_active() || app::app_ax_active()
}

/// Whether macOS reports an active screen reader (`NSWorkspace.isVoiceOverEnabled`).
/// Returns `false` for Switch Control, `AXEnhancedUserInterface`, or `AXManualAccessibility`
/// alone.
#[cfg(all(feature = "accessibility", target_os = "macos"))]
#[doc(hidden)] pub fn screen_reader_active() -> bool {
    app::voiceover_active()
}

#[cfg(all(feature = "accessibility", target_os = "macos"))]
#[allow(unsafe_code)]
mod native {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use rune_a11y::macos::{MacEventDiff, MacEventSpec};
    use rune_core::SmallBuf;
    use rune_runtime::a11y::batch::{A11yCommitBatch, RecycledBatchBufs};

    use super::super::worker::{QueuedBatch, UrgentA11yOp, WorkerTarget};

    use rune_objc::app_kit::{NSView, NSWorkspace};
    use rune_objc::foundation::{NSArray, NSNotification, NSNotificationCenter, NSObject, NSPoint};
    use rune_objc::{AnyObject, NSString, RcBlock, Retained, Weak, autoreleasepool, lookup_class};
    use winit::platform::macos::{MacosA11yQuery, MacosA11yViewHandler, WindowExtMacOS};

    use crate::a11y::{Actions, Activation, Shared};
    use super::{app, state};

    #[doc(hidden)] pub struct MacActivation {
        inner: Activation,
        #[doc(hidden)] pub direct_view_active: Arc<AtomicBool>,
    }

    impl rune_a11y::ActivationHandler for MacActivation {
        fn request_initial_tree(&mut self) -> Option<rune_a11y::TreeUpdate> {
            app::note_direct_view_activation(&self.direct_view_active);
            self.inner.request_initial_tree()
        }
    }

    #[doc(hidden)] pub struct AdapterState {
        #[doc(hidden)] pub adapter: rune_a11y::macos::Adapter,
        #[doc(hidden)] pub activation: MacActivation,
    }

    struct RuneViewA11yHandler {
        #[doc(hidden)] pub state: Rc<RefCell<AdapterState>>,
    }

    impl RuneViewA11yHandler {
        fn begin_query(&self) -> Option<rune_a11y::macos::QueryContext> {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return None;
            };
            let state = &mut *state;
            state.adapter.begin_ax_query(&mut state.activation)
        }
    }

    impl MacosA11yViewHandler for RuneViewA11yHandler {
        fn accessibility_children(&self, _view: &NSView) -> MacosA11yQuery<Retained<NSArray>> {
            let Some(query) = self.begin_query() else {
                return MacosA11yQuery::FallbackToSuper;
            };
            MacosA11yQuery::Handled(Some(query.view_children()))
        }

        fn accessibility_focused_ui_element(
            &self,
            _view: &NSView,
        ) -> MacosA11yQuery<Retained<NSObject>> {
            let Some(query) = self.begin_query() else {
                return MacosA11yQuery::FallbackToSuper;
            };
            MacosA11yQuery::Handled(query.focus())
        }

        fn accessibility_hit_test(
            &self,
            view: &NSView,
            point: NSPoint,
        ) -> MacosA11yQuery<Retained<NSObject>> {
            let Some(query) = self.begin_query() else {
                return MacosA11yQuery::FallbackToSuper;
            };
            // Both `self.state` RefCell borrow and `SharedA11yTree` lock are released before
            // `query.hit_test` runs AppKit coordinate conversion on `view`.
            match query.hit_test(view, point) {
                Some(hit) => MacosA11yQuery::Handled(Some(hit)),
                None => MacosA11yQuery::FallbackToSuper,
            }
        }
    }

    enum HandlerDetach {
        RuneView(u64),
        Custom(Option<Box<dyn FnOnce()>>),
    }

    #[doc(hidden)] pub struct Adapter {
        #[doc(hidden)] pub state: Rc<RefCell<AdapterState>>,
        #[doc(hidden)] pub view: Weak<NSView>,
        detach: HandlerDetach,
        #[doc(hidden)] pub shared: Arc<Shared>,
        #[doc(hidden)] pub direct_view_active: Arc<AtomicBool>,
        workspace_options_dirty: Arc<AtomicBool>,
        #[doc(hidden)] pub lease: state::DirectViewLease,
        pending_events: Arc<Mutex<VecDeque<MacEventSpec>>>,
        pending_full_tree: Arc<Mutex<Option<rune_a11y::SharedA11yTree>>>,
        _display_options: DisplayOptions,
        registration: state::WindowRegistration,
    }

    struct MacCommit<'a> {
        promoted: &'a mut bool,
        host_focused: bool,
        needs_promote: bool,
        diff: MacEventDiff,
    }

    impl crate::a11y::tree::TreeCommitTarget for MacCommit<'_> {
        fn commit_full(
            &mut self,
            shared: &mut rune_a11y::SharedA11yTree,
            apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
            apply_diff: &mut dyn FnMut(
                &mut rune_a11y::A11yTree,
                &mut dyn rune_a11y::BridgeChangeHandler,
            ),
        ) {
            if !*self.promoted {
                let mut tree = shared.write();
                apply_reset(&mut tree);
                tree.set_host_focused(self.host_focused);
                *self.promoted = true;
                self.needs_promote = true;
            } else {
                let mut tree = shared.write();
                apply_diff(&mut tree, &mut self.diff);
            }
        }

        fn commit_delta(
            &mut self,
            shared: &mut rune_a11y::SharedA11yTree,
            apply: &mut dyn FnMut(
                &mut rune_a11y::A11yTree,
                &mut dyn rune_a11y::BridgeChangeHandler,
            ),
        ) {
            if !*self.promoted {
                apply(&mut shared.write(), &mut rune_a11y::NoopChangeHandler);
            } else {
                apply(&mut shared.write(), &mut self.diff);
            }
        }
    }

    /// Off-thread worker target executing macOS `SharedA11yTree` commits and `MacEventDiff`,
    /// queuing `SmallBuf<MacEventSpec, 4>` for main-thread `NSAccessibilityPostNotification*`.
    pub(crate) struct MacWorkerTarget {
        tree: rune_a11y::SharedA11yTree,
        promoted: bool,
        host_focused: bool,
        pending_events: Arc<Mutex<VecDeque<MacEventSpec>>>,
        pending_full_tree: Arc<Mutex<Option<rune_a11y::SharedA11yTree>>>,
        wake: crate::Waker,
    }

    impl MacWorkerTarget {
        fn publish(
            &self,
            needs_promote: bool,
            specs: SmallBuf<MacEventSpec, 4>,
            needs_reconcile: bool,
            shutting_down: &AtomicBool,
        ) {
            if needs_promote {
                *self.pending_full_tree.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(self.tree.clone());
            }
            let had_specs = !specs.is_empty();
            if had_specs {
                self.pending_events
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(specs);
            }
            // All locks are dropped before firing `WakeEvent::A11y`.
            if (needs_promote || had_specs || needs_reconcile)
                && !shutting_down.load(Ordering::Acquire)
            {
                (self.wake)();
            }
        }
    }

    impl WorkerTarget for MacWorkerTarget {
        type ThreadGuard = ();

        fn enter_thread(&self) {}

        fn apply_urgent(&mut self, op: UrgentA11yOp, shutting_down: &AtomicBool) {
            match op {
                UrgentA11yOp::HostFocus { focused, .. } => {
                    self.host_focused = focused;
                    if !self.promoted {
                        return;
                    }
                    let mut diff = MacEventDiff::new();
                    {
                        self.tree.write().update_host_focus(focused, &mut diff);
                    }
                    if !shutting_down.load(Ordering::Acquire) {
                        self.publish(false, diff.into_specs(), false, shutting_down);
                    }
                }
                UrgentA11yOp::FocusOnly { focus } => {
                    self.apply_batch(
                        QueuedBatch {
                            batch: A11yCommitBatch::FocusOnly { focus },
                            host_focus: None,
                            motion: false,
                        },
                        shutting_down,
                    );
                }
                UrgentA11yOp::AnnounceOnly { focus, pass, print, announcer } => {
                    self.apply_batch(
                        QueuedBatch {
                            batch: A11yCommitBatch::AnnounceOnly { focus, pass, print, announcer },
                            host_focus: None,
                            motion: false,
                        },
                        shutting_down,
                    );
                }
            }
        }

        fn apply_batch(&mut self, queued: QueuedBatch, shutting_down: &AtomicBool) {
            let mut scratch = RecycledBatchBufs::default();
            self.apply_batch_recycling(queued, &mut scratch, shutting_down);
        }

        fn apply_batch_recycling(
            &mut self,
            mut queued: QueuedBatch,
            recycle: &mut RecycledBatchBufs,
            shutting_down: &AtomicBool,
        ) {
            queued.batch.expand_deferred();
            let mut commit = MacCommit {
                promoted: &mut self.promoted,
                host_focused: self.host_focused,
                needs_promote: false,
                diff: MacEventDiff::new(),
            };
            let outcome = queued
                .batch
                .commit_to_target_recycling(&mut self.tree, &mut commit, None, Some(recycle));
            let needs_promote = commit.needs_promote;
            let needs_reconcile = !outcome.committed_deferred_ids.is_empty();
            if !shutting_down.load(Ordering::Acquire) {
                let specs = commit.diff.into_specs();
                self.publish(needs_promote, specs, needs_reconcile, shutting_down);
            }
        }
    }

    impl Adapter {
        #[doc(hidden)] pub fn new(
            window: &winit::window::Window,
            activation: Activation,
            actions: Actions,
        ) -> Option<Self> {
            let ns_view = window.ns_view()?;
            Self::for_view_inner(&ns_view, activation, actions, |handler| {
                window
                    .set_a11y_view_handler(Some(handler))
                    .map(HandlerDetach::RuneView)
            })
        }

        #[doc(hidden)] pub fn for_view(
            ns_view: &Retained<NSView>,
            activation: Activation,
            actions: Actions,
            install: impl FnOnce(Rc<dyn MacosA11yViewHandler>) -> Option<Box<dyn FnOnce()>>,
        ) -> Option<Self> {
            Self::for_view_inner(ns_view, activation, actions, |handler| {
                install(handler).map(|detach| HandlerDetach::Custom(Some(detach)))
            })
        }

        fn for_view_inner(
            ns_view: &Retained<NSView>,
            activation: Activation,
            actions: Actions,
            install: impl FnOnce(Rc<dyn MacosA11yViewHandler>) -> Option<HandlerDetach>,
        ) -> Option<Self> {
            let view_ptr = ns_view.as_ptr();
            let view = Weak::from_retained(ns_view);
            app::install();
            let shared = activation.0.clone();
            let (registration, direct_view_active) = app::register_window(&shared);
            let workspace_options_dirty = Arc::new(AtomicBool::new(false));
            let _display_options = DisplayOptions::watch(
                Arc::clone(&shared),
                Arc::clone(&workspace_options_dirty),
            );
            let mac_activation = MacActivation {
                inner: activation,
                direct_view_active: Arc::clone(&direct_view_active),
            };
            // SAFETY: `view_ptr` is a valid `NSView` that outlives the adapter (the window owns it,
            // and hosts drop the adapter before the window).
            let core_adapter =
                unsafe { rune_a11y::macos::Adapter::new(view_ptr.cast(), false, actions) };
            let state = Rc::new(RefCell::new(AdapterState {
                adapter: core_adapter,
                activation: mac_activation,
            }));
            let handler: Rc<dyn MacosA11yViewHandler> =
                Rc::new(RuneViewA11yHandler { state: Rc::clone(&state) });
            let detach = install(handler)?;
            Some(Adapter {
                state,
                view,
                detach,
                shared,
                direct_view_active,
                workspace_options_dirty,
                lease: state::DirectViewLease::Inactive,
                pending_events: Arc::new(Mutex::new(VecDeque::new())),
                pending_full_tree: Arc::new(Mutex::new(None)),
                _display_options,
                registration,
            })
        }
    }

    impl Drop for Adapter {
        fn drop(&mut self) {
            match &mut self.detach {
                HandlerDetach::RuneView(token) => {
                    if let Some(view) = self.view.load() {
                        winit::platform::macos::clear_a11y_view_handler(&view, *token);
                    }
                }
                HandlerDetach::Custom(detach) => {
                    if let Some(f) = detach.take() {
                        f();
                    }
                }
            }
            let dropped = self
                .state
                .try_borrow_mut()
                .ok()
                .and_then(|mut s| s.adapter.take_active_context());
            drop(dropped);
        }
    }

    impl crate::a11y::tree::TreeCommitTarget for Adapter {
        fn commit_full(
            &mut self,
            shared: &mut rune_a11y::SharedA11yTree,
            apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
            apply_diff: &mut dyn FnMut(
                &mut rune_a11y::A11yTree,
                &mut dyn rune_a11y::BridgeChangeHandler,
            ),
        ) {
            let events = self
                .state
                .borrow_mut()
                .adapter
                .commit_shared_full(shared, apply_reset, apply_diff);
            if let Some(events) = events {
                rune_a11y::macos::Adapter::raise_events(events);
            }
        }

        fn commit_delta(
            &mut self,
            shared: &mut rune_a11y::SharedA11yTree,
            apply: &mut dyn FnMut(
                &mut rune_a11y::A11yTree,
                &mut dyn rune_a11y::BridgeChangeHandler,
            ),
        ) {
            let events = self
                .state
                .borrow_mut()
                .adapter
                .commit_shared_delta(shared, apply);
            if let Some(events) = events {
                rune_a11y::macos::Adapter::raise_events(events);
            }
        }
    }

    impl Adapter {
        pub(crate) fn make_worker_target(
            &self,
            initial_shared: rune_a11y::SharedA11yTree,
            wake: crate::Waker,
        ) -> MacWorkerTarget {
            let (active_tree, host_focused) = self
                .state
                .try_borrow()
                .ok()
                .map(|s| (s.adapter.active_shared_tree(), s.adapter.is_view_focused()))
                .unwrap_or((None, false));
            let (tree, promoted) = match active_tree {
                Some(tree) => (tree, true),
                None => (initial_shared, false),
            };
            MacWorkerTarget {
                tree,
                promoted,
                host_focused,
                pending_events: Arc::clone(&self.pending_events),
                pending_full_tree: Arc::clone(&self.pending_full_tree),
                wake,
            }
        }

        pub(crate) fn set_view_focused(&mut self, focused: bool) {
            if let Ok(mut s) = self.state.try_borrow_mut() {
                s.adapter.set_view_focused(focused);
            }
        }

        pub(crate) fn clear_pending_events(&self) {
            *self.pending_full_tree.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.pending_events.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }

        pub(crate) fn drain_pending_events(&mut self) {
            let full_tree = self
                .pending_full_tree
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(shared) = full_tree {
                let events = self
                    .state
                    .try_borrow_mut()
                    .ok()
                    .and_then(|mut s| s.adapter.promote_shared_tree(shared));
                if let Some(events) = events {
                    rune_a11y::macos::Adapter::raise_events(events);
                }
            }
            let specs: Vec<MacEventSpec> = {
                let mut q = self.pending_events.lock().unwrap_or_else(|e| e.into_inner());
                q.drain(..).collect()
            };
            if !specs.is_empty() {
                let events = self
                    .state
                    .try_borrow()
                    .ok()
                    .and_then(|s| s.adapter.wrap_event_specs(specs));
                if let Some(events) = events {
                    rune_a11y::macos::Adapter::raise_events(events);
                }
            }
        }

        #[doc(hidden)] pub fn focus(&mut self, focused: bool) {
            let events = self.state.borrow_mut().adapter.update_view_focus_state(focused);
            if let Some(events) = events {
                rune_a11y::macos::Adapter::raise_events(events);
            }
        }

        #[doc(hidden)] pub fn ensure_active(&mut self) {
            if let Ok(mut state) = self.state.try_borrow_mut() {
                let _transitioned = state.adapter.activate_placeholder();
            }
            let now = crate::time::now();
            if self.workspace_options_dirty.swap(false, Ordering::AcqRel) {
                let _ = state::step_direct_view_lease(
                    &mut self.lease,
                    state::DirectViewEvent::WorkspaceOptionsChanged { now },
                );
            }
            if self.direct_view_active.load(Ordering::Acquire)
                && self.lease == state::DirectViewLease::Inactive
            {
                let _ = state::step_direct_view_lease(
                    &mut self.lease,
                    state::DirectViewEvent::Activated { now },
                );
            }
        }

        #[doc(hidden)] pub fn deactivate(&mut self) {
            let _ = state::step_direct_view_lease(
                &mut self.lease,
                state::DirectViewEvent::Disarmed,
            );
            let dropped = self
                .state
                .try_borrow_mut()
                .ok()
                .and_then(|mut s| s.adapter.take_active_context());
            drop(dropped);
        }

        #[doc(hidden)] pub fn idle_deadline(&self) -> Option<crate::time::Instant> {
            self.lease.deadline()
        }

        #[doc(hidden)] pub fn try_deactivate_idle(&mut self, now: crate::time::Instant) -> bool {
            if self.workspace_options_dirty.swap(false, Ordering::AcqRel) {
                let _ = state::step_direct_view_lease(
                    &mut self.lease,
                    state::DirectViewEvent::WorkspaceOptionsChanged { now },
                );
            }
            let outcome = state::poll_direct_view_lease(
                &mut self.lease,
                &self.registration,
                &self.direct_view_active,
                &self.shared,
                now,
                || {
                    self.state
                        .try_borrow()
                        .ok()
                        .and_then(|s| s.adapter.last_ax_query_elapsed())
                },
                app::workspace_at_active,
            );
            if outcome == state::LeaseTickOutcome::Deactivated {
                let dropped = self
                    .state
                    .try_borrow_mut()
                    .ok()
                    .and_then(|mut s| s.adapter.take_active_context());
                drop(dropped);
                return true;
            }
            false
        }
    }

    /// The workspace's accessibility display options (Increase Contrast, Reduce Motion, Reduce
    /// Transparency) changed: the runtime reads them again at once, as Windows' `WM_SETTINGCHANGE`
    /// does (`windows.rs`), rather than at the window's next activation. Also re-evaluates any
    /// deferred `NSApplication` accessibility deactivation once VoiceOver / Switch Control turns off.
    #[doc(hidden)] pub struct DisplayOptions {
        center: Option<Retained<NSNotificationCenter>>,
        token: Option<Retained<AnyObject>>,
    }

    impl DisplayOptions {
        fn watch(shared: Arc<Shared>, workspace_options_dirty: Arc<AtomicBool>) -> Self {
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                app::on_workspace_display_options_changed();
                workspace_options_dirty.store(true, Ordering::Release);
                shared.push(|i| i.settings = true);
            });
            autoreleasepool(|| {
                let Some(center) = lookup_class(c"NSWorkspace")
                    .map(|_| NSWorkspace::shared_workspace().notification_center())
                else {
                    return DisplayOptions { center: None, token: None };
                };
                let name = NSString::from_str(
                    "NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification",
                );
                // SAFETY: `center` is NSWorkspace's process-lifetime notification center; `block`
                // captures only `'static + Send + Sync` state (`Arc<AtomicBool>`, `Arc<Shared>`).
                // `add_observer_for_name` copies `block` and retains the returned `+0` opaque
                // observer token before the pool drains, and `Drop` removes it via
                // `remove_observer`.
                let token = unsafe { center.add_observer_for_name(Some(&name), None, None, &block) };
                DisplayOptions { center: Some(center), token: Some(token) }
            })
        }
    }

    impl Drop for DisplayOptions {
        fn drop(&mut self) {
            if let (Some(center), Some(token)) = (&self.center, &self.token) {
                center.remove_observer(token);
            }
        }
    }
}

#[cfg(all(feature = "accessibility", target_os = "macos"))]
#[doc(hidden)] pub use native::Adapter;
#[cfg(all(feature = "accessibility", target_os = "macos"))]
pub(crate) use native::MacWorkerTarget;
