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

#[cfg(all(feature = "accessibility", target_os = "macos"))]
#[allow(unsafe_code)]
mod native {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use objc2::runtime::{AnyClass, AnyObject};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::super::{Actions, Activation, Shared};
    use super::{app, state};

    struct MacActivation {
        inner: Activation,
        direct_view_active: Arc<AtomicBool>,
    }

    impl accesskit::ActivationHandler for MacActivation {
        fn request_initial_tree(&mut self) -> Option<accesskit::TreeUpdate> {
            app::note_direct_view_activation(&self.direct_view_active);
            self.inner.request_initial_tree()
        }
    }

    pub(in super::super) struct Adapter {
        adapter: accesskit_macos::SubclassingAdapter,
        _display_options: DisplayOptions,
        _registration: state::WindowRegistration,
    }

    impl Adapter {
        pub(in super::super) fn new(
            window: &winit::window::Window,
            activation: Activation,
            actions: Actions,
        ) -> Option<Self> {
            let RawWindowHandle::AppKit(h) = window.window_handle().ok()?.as_raw() else {
                return None;
            };
            let view = h.ns_view.as_ptr();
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
            let (_registration, direct_view_active) = app::register_window(&activation.0);
            let _display_options = DisplayOptions::watch(activation.0.clone());
            let mac_activation = MacActivation { inner: activation, direct_view_active };
            // SAFETY: `view` is a valid NSView that outlives the adapter (the window owns it, and
            // hosts drop the adapter before the window).
            let adapter =
                unsafe { accesskit_macos::SubclassingAdapter::new(view, mac_activation, actions) };
            Some(Adapter { adapter, _display_options, _registration })
        }

        pub(in super::super) fn update(&mut self, update: accesskit::TreeUpdate) {
            if let Some(events) = self.adapter.update_if_active(|| update) {
                events.raise();
            }
        }

        pub(in super::super) fn focus(&mut self, focused: bool) {
            if let Some(events) = self.adapter.update_view_focus_state(focused) {
                events.raise();
            }
        }

        pub(in super::super) fn ensure_active(&mut self) {
            let _transitioned = self.adapter.activate_placeholder();
        }

        pub(in super::super) fn deactivate(&mut self) {
            let _was_active = self.adapter.deactivate();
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
        fn watch(shared: Arc<Shared>) -> Self {
            use objc2::{class, msg_send};
            let block = block2::RcBlock::new(move |_: *mut AnyObject| {
                app::on_workspace_display_options_changed();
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
