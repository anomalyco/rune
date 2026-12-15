//! NSAccessibility for a window: AccessKit subclasses winit's content view at run time to
//! answer for its children, focus and hit tests, and `NSApplication` observes
//! `AXManualAccessibility` and `AXEnhancedUserInterface` for lazy accessibility activation.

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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use winit::platform::macos::WindowExtMacOS;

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

    pub(in super::super) struct Adapter {
        adapter: rune_a11y::macos::SubclassingAdapter,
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
            let mtm = MainThreadMarker::new()?;
            let ns_view = window.ns_view(mtm)?;
            let view = Retained::as_ptr(&ns_view).cast_mut().cast();
            // AccessKit can't subclass a view key-value observing already subclassed (it would
            // panic): such a view keeps no tree, and says so.
            // SAFETY: `view` is winit's live NSView; `class` takes no arguments.
            let (reported, actual): (&AnyClass, &AnyClass) = unsafe {
                let object = &*(view as *const AnyObject);
                (objc2::msg_send![object, class], object.class())
            };
            if !std::ptr::eq(reported, actual) {
                eprintln!(
                    "rune: accessibility unavailable for a window: its view is already observed ({})",
                    actual.name().to_string_lossy()
                );
                return None;
            }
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
            // SAFETY: `view` is a valid NSView that outlives the adapter (the window owns it, and
            // hosts drop the adapter before the window).
            let adapter =
                unsafe { rune_a11y::macos::SubclassingAdapter::new(view, mac_activation, actions) };
            Some(Adapter {
                adapter,
                shared,
                direct_view_active,
                workspace_options_dirty,
                lease: state::DirectViewLease::Inactive,
                _display_options,
                registration,
            })
        }

    }

    impl super::super::tree::TreeCommitTarget for Adapter {
        fn commit_full(
            &mut self,
            shared: &mut rune_a11y::SharedA11yTree,
            apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
            apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
        ) {
            if let Some(events) = self
                .adapter
                .commit_shared_full(shared, apply_reset, apply_diff)
            {
                rune_a11y::macos::SubclassingAdapter::raise_events(events);
            }
        }

        fn commit_delta(
            &mut self,
            shared: &mut rune_a11y::SharedA11yTree,
            apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
        ) {
            if let Some(events) = self.adapter.commit_shared_delta(shared, apply) {
                rune_a11y::macos::SubclassingAdapter::raise_events(events);
            }
        }
    }

    impl Adapter {

        pub(in super::super) fn focus(&mut self, focused: bool) {
            if let Some(events) = self.adapter.update_view_focus_state(focused) {
                rune_a11y::macos::SubclassingAdapter::raise_events(events);
            }
        }

        pub(in super::super) fn ensure_active(&mut self) {
            let _transitioned = self.adapter.activate_placeholder();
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
            let _was_active = self.adapter.deactivate();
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
                || self.adapter.last_ax_query_elapsed(),
                app::workspace_at_active,
            );
            if outcome == state::LeaseTickOutcome::Deactivated {
                let _was_active = self.adapter.deactivate();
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
        center: Option<objc2::rc::Retained<AnyObject>>,
        token: Option<objc2::rc::Retained<AnyObject>>,
    }

    impl DisplayOptions {
        fn watch(shared: Arc<Shared>, workspace_options_dirty: Arc<AtomicBool>) -> Self {
            use objc2::{class, msg_send};
            let block = block2::RcBlock::new(move |_: *mut AnyObject| {
                app::on_workspace_display_options_changed();
                workspace_options_dirty.store(true, Ordering::Release);
                shared.push(|i| i.settings = true);
            });
            // SAFETY: main thread (the adapter is made there); NSWorkspace's notification center
            // lives for the process; the token is removed in Drop.
            unsafe {
                let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
                let center: Option<objc2::rc::Retained<AnyObject>> =
                    msg_send![workspace, notificationCenter];
                let Some(center) = center else {
                    return DisplayOptions { center: None, token: None };
                };
                let name = objc2_foundation::NSString::from_str(
                    "NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification",
                );
                let token: Option<objc2::rc::Retained<AnyObject>> = msg_send![
                    &*center,
                    addObserverForName: &*name,
                    object: std::ptr::null::<AnyObject>(),
                    queue: std::ptr::null::<AnyObject>(),
                    usingBlock: &*block
                ];
                DisplayOptions { center: Some(center), token }
            }
        }
    }

    impl Drop for DisplayOptions {
        fn drop(&mut self) {
            if let (Some(center), Some(token)) = (&self.center, &self.token) {
                // SAFETY: the token came from this center's addObserverForName.
                unsafe {
                    let _: () = objc2::msg_send![&**center, removeObserver: &**token];
                }
            }
        }
    }
}

#[cfg(all(feature = "accessibility", target_os = "macos"))]
pub(super) use native::Adapter;
