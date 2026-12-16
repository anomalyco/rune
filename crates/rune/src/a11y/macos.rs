//! NSAccessibility for a window: `RuneView` natively delegates `accessibilityChildren`,
//! `accessibilityFocusedUIElement`, `accessibilityHitTest:`, and `isAccessibilityElement`
//! through `MacosA11yViewHandler`, and `NSApplication` observes `AXManualAccessibility` and
//! `AXEnhancedUserInterface` for lazy accessibility activation.

pub(super) mod state;

#[cfg(all(feature = "accessibility", target_os = "macos"))]
mod app;

#[cfg(all(feature = "accessibility", target_os = "macos"))]
pub(crate) fn install_app_accessibility() {
    app::install();
}

/// Whether macOS reports an active system assistive client (`NSWorkspace` VoiceOver or Switch
/// Control) or already-active app-level `AXManualAccessibility` / `AXEnhancedUserInterface`.
#[cfg(all(feature = "accessibility", target_os = "macos"))]
pub(crate) fn assistive_client_active() -> bool {
    app::workspace_at_active() || app::app_ax_active()
}

/// Whether macOS reports an active screen reader (`NSWorkspace` VoiceOver or Switch Control, or
/// `AXEnhancedUserInterface`). Returns `false` when only `AXManualAccessibility` is set.
#[cfg(all(feature = "accessibility", target_os = "macos"))]
pub(crate) fn screen_reader_active() -> bool {
    app::workspace_at_active() || app::enhanced_ui_active()
}

#[cfg(all(feature = "accessibility", target_os = "macos"))]
#[allow(unsafe_code)]
mod native {
    use std::cell::RefCell;
    use std::ptr::{self, NonNull};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use rune_objc::app_kit::{NSView, NSWorkspace};
    use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSPoint};
    use rune_objc::{AnyObject, NSString, RcBlock, Retained, Weak, autoreleasepool, lookup_class};
    use winit::platform::macos::{MacosA11yQuery, MacosA11yViewHandler, WindowExtMacOS};

    use super::super::{Actions, Activation, Shared};
    use super::{app, state};

    struct MacActivation {
        inner: Activation,
        direct_view_active: Arc<AtomicBool>,
    }

    impl rune_a11y::ActivationHandler for MacActivation {
        fn request_initial_tree(&mut self) -> Option<rune_a11y::TreeUpdate> {
            app::note_direct_view_activation(&self.direct_view_active);
            self.inner.request_initial_tree()
        }
    }

    struct AdapterState {
        adapter: rune_a11y::macos::Adapter,
        activation: MacActivation,
    }

    struct RuneViewA11yHandler {
        state: Rc<RefCell<AdapterState>>,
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

    // TODO(rune-objc): drop bridge once rune-window switches
    /// Transfers a `+1` retain count from `rune_objc::Retained` to `objc2::rc::Retained`
    /// without retaining or releasing the underlying Objective-C object.
    ///
    /// # Safety
    ///
    /// `retained` must point to a valid Objective-C instance compatible with `U`.
    #[inline]
    unsafe fn into_objc2_retained<T, U: objc2::Message>(
        retained: Retained<T>,
    ) -> objc2::rc::Retained<U> {
        let raw = retained.into_raw().cast::<U>();
        // SAFETY: `retained` transfers an owned `+1` retain count for a valid, non-null object
        // compatible with `U`.
        unsafe { objc2::rc::Retained::from_raw(raw) }.expect("Retained::into_raw is non-null")
    }

    // TODO(rune-objc): drop bridge once rune-window switches
    impl MacosA11yViewHandler for RuneViewA11yHandler {
        fn accessibility_children(
            &self,
            _view: &objc2_app_kit::NSView,
        ) -> MacosA11yQuery<objc2::rc::Retained<objc2_foundation::NSArray<objc2_foundation::NSObject>>>
        {
            let Some(query) = self.begin_query() else {
                return MacosA11yQuery::FallbackToSuper;
            };
            let children = query.view_children();
            // SAFETY: `children` is a `+1` retained `NSArray` of `NSObject` subclasses; ownership
            // transfers directly to `objc2::rc::Retained` with no retain-count change.
            let bridged = unsafe { into_objc2_retained(children) };
            MacosA11yQuery::Handled(Some(bridged))
        }

        fn accessibility_focused_ui_element(
            &self,
            _view: &objc2_app_kit::NSView,
        ) -> MacosA11yQuery<objc2::rc::Retained<objc2_foundation::NSObject>> {
            let Some(query) = self.begin_query() else {
                return MacosA11yQuery::FallbackToSuper;
            };
            let focused = query.focus().map(|obj| {
                // SAFETY: `obj` is a `+1` retained `NSObject` (`PlatformNode`); ownership
                // transfers directly to `objc2::rc::Retained` with no retain-count change.
                unsafe { into_objc2_retained(obj) }
            });
            MacosA11yQuery::Handled(focused)
        }

        fn accessibility_hit_test(
            &self,
            view: &objc2_app_kit::NSView,
            point: objc2_foundation::NSPoint,
        ) -> MacosA11yQuery<objc2::rc::Retained<objc2_foundation::NSObject>> {
            let Some(query) = self.begin_query() else {
                return MacosA11yQuery::FallbackToSuper;
            };
            // SAFETY: `view` is a live `NSView` borrowed for this call; `rune_objc::app_kit::NSView`
            // is an align-1 zero-sized opaque `RefType` wrapper for the same Objective-C object.
            let rune_view = unsafe {
                NonNull::new_unchecked(ptr::from_ref(view).cast_mut().cast::<NSView>()).as_ref()
            };
            let rune_point = NSPoint::new(point.x, point.y);
            // Both `self.state` RefCell borrow and `SharedA11yTree` lock are released before
            // `query.hit_test` runs AppKit coordinate conversion on `view`.
            let hit = query.hit_test(rune_view, rune_point).map(|obj| {
                // SAFETY: `obj` is a `+1` retained `NSObject` (`PlatformNode`); ownership
                // transfers directly to `objc2::rc::Retained` with no retain-count change.
                unsafe { into_objc2_retained(obj) }
            });
            MacosA11yQuery::Handled(hit)
        }
    }

    pub(in super::super) struct Adapter {
        state: Rc<RefCell<AdapterState>>,
        view: Weak<NSView>,
        handler_token: u64,
        shared: Arc<Shared>,
        direct_view_active: Arc<AtomicBool>,
        workspace_options_dirty: Arc<AtomicBool>,
        lease: state::DirectViewLease,
        _display_options: DisplayOptions,
        registration: state::WindowRegistration,
    }

    impl Adapter {
        pub(in super::super) fn new(
            window: &winit::window::Window,
            activation: Activation,
            actions: Actions,
        ) -> Option<Self> {
            // TODO(rune-objc): drop bridge once rune-window switches
            let mtm = objc2::MainThreadMarker::new()?;
            let ns_view = window.ns_view(mtm)?;
            let view_ptr = objc2::rc::Retained::as_ptr(&ns_view).cast_mut();
            // SAFETY: `ns_view` keeps the live `NSView` alive across `Weak::from_raw`, and
            // `NSView` supports Objective-C zeroing weak references.
            let view = unsafe { Weak::from_raw(view_ptr.cast::<NSView>()) };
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
            let handler_token = window.set_a11y_view_handler(Some(handler))?;
            Some(Adapter {
                state,
                view,
                handler_token,
                shared,
                direct_view_active,
                workspace_options_dirty,
                lease: state::DirectViewLease::Inactive,
                _display_options,
                registration,
            })
        }
    }

    impl Drop for Adapter {
        fn drop(&mut self) {
            if let Some(view) = self.view.load() {
                // TODO(rune-objc): drop bridge once rune-window switches
                // SAFETY: `view` is a live retained `NSView`; `objc2_app_kit::NSView` is an
                // align-1 zero-sized opaque wrapper for the same Objective-C object.
                let objc2_view = unsafe {
                    NonNull::new_unchecked(view.as_ptr().cast::<objc2_app_kit::NSView>()).as_ref()
                };
                winit::platform::macos::clear_a11y_view_handler(objc2_view, self.handler_token);
            }
            let dropped = self
                .state
                .try_borrow_mut()
                .ok()
                .and_then(|mut s| s.adapter.take_active_context());
            drop(dropped);
        }
    }

    impl super::super::tree::TreeCommitTarget for Adapter {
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
        pub(in super::super) fn focus(&mut self, focused: bool) {
            let events = self.state.borrow_mut().adapter.update_view_focus_state(focused);
            if let Some(events) = events {
                rune_a11y::macos::Adapter::raise_events(events);
            }
        }

        pub(in super::super) fn ensure_active(&mut self) {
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

        pub(in super::super) fn deactivate(&mut self) {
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

        pub(in super::super) fn idle_deadline(&self) -> Option<crate::time::Instant> {
            self.lease.deadline()
        }

        pub(in super::super) fn try_deactivate_idle(&mut self, now: crate::time::Instant) -> bool {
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
    struct DisplayOptions {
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
pub(super) use native::Adapter;
