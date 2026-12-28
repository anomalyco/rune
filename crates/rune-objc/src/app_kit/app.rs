//! Objective-C wrappers for [`NSApplication`] and [`NSDockTile`].

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::{NSArray, NSDate, NSDictionary};
use crate::macros::{opt_ns_str, opt_ptr, responds_to};
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSInteger, from_objc_bool, objc_bool};
use crate::{class, msg_send, sel};

use super::enums::{NSApplicationActivationPolicy, NSRequestUserAttentionType};
use super::flags::NSApplicationPresentationOptions;
#[cfg(feature = "foundation")]
use super::flags::NSEventMask;
use super::sys::{
    NSAppearance, NSApplication, NSDockTile, NSEvent, NSImage, NSMenu, NSRunningApplication,
    NSWindow,
};

impl NSApplication {
    /// Returns (and initializes if needed) the shared `NSApplication` singleton.
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn shared_application() -> Retained<Self> {
        let cls = class!(NSApplication);
        // SAFETY: `+[NSApplication sharedApplication]` returns the process singleton.
        let raw: *mut Self = unsafe { msg_send![cls, sharedApplication] };
        // SAFETY: Retains the singleton pointer.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSApplication sharedApplication] returned NULL")
    }

    /// Returns the application's current activation policy.
    #[inline]
    pub fn activation_policy(&self) -> NSApplicationActivationPolicy {
        // SAFETY: `self` is a valid `NSApplication`.
        unsafe { msg_send![self.as_objc_ptr(), activationPolicy] }
    }

    /// Sets the application's activation policy, returning `true` on success.
    #[inline]
    pub fn set_activation_policy(&self, policy: NSApplicationActivationPolicy) -> bool {
        // SAFETY: `self` is a valid `NSApplication`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), setActivationPolicy: policy] };
        from_objc_bool(ok)
    }

    /// Returns the active system UI presentation options.
    #[inline]
    pub fn presentation_options(&self) -> NSApplicationPresentationOptions {
        // SAFETY: `self` is a valid `NSApplication`.
        unsafe { msg_send![self.as_objc_ptr(), presentationOptions] }
    }

    /// Sets the system UI presentation options.
    #[inline]
    pub fn set_presentation_options(&self, options: NSApplicationPresentationOptions) {
        // SAFETY: `self` is a valid `NSApplication`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPresentationOptions: options];
        }
    }

    /// Returns `true` if this application is currently active (`isActive`).
    #[inline]
    pub fn is_active(&self) -> bool {
        // SAFETY: `self` is a valid `NSApplication`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isActive] };
        from_objc_bool(ok)
    }

    /// Returns `true` if this application is currently hidden (`isHidden`).
    #[inline]
    pub fn is_hidden(&self) -> bool {
        // SAFETY: `self` is a valid `NSApplication`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isHidden] };
        from_objc_bool(ok)
    }

    /// Activates the application using `-[NSApplication activate]` (macOS 14+),
    /// falling back to `-[NSApplication activateIgnoringOtherApps:]` on older releases.
    #[inline]
    pub fn activate(&self) {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `NSApplication`.
        if unsafe { responds_to(obj, sel!(activate)) } {
            // SAFETY: Verified above that `obj` responds to `activate`.
            unsafe {
                let (): () = msg_send![obj, activate];
            }
        } else {
            self.activate_ignoring_other_apps(true);
        }
    }

    /// Activates the application (`activateIgnoringOtherApps:`).
    #[inline]
    pub fn activate_ignoring_other_apps(&self, ignore_other_apps: bool) {
        // SAFETY: `self` is a valid `NSApplication`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                activateIgnoringOtherApps: objc_bool(ignore_other_apps)
            ];
        }
    }

    /// Yields cooperative activation to an application with `bundle_identifier`
    /// (`-[NSApplication yieldActivationToApplicationWithBundleIdentifier:]`, macOS 14+), even if
    /// that application is not yet running.
    ///
    /// Returns `true` when the selector is available and invoked, or `false` on older releases.
    #[inline]
    pub fn yield_activation_to_bundle_identifier(&self, bundle_identifier: &NSString) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `NSApplication`.
        if unsafe { responds_to(obj, sel!(yieldActivationToApplicationWithBundleIdentifier:)) } {
            // SAFETY: Verified above that `obj` responds to
            // `yieldActivationToApplicationWithBundleIdentifier:`, and `bundle_identifier` is a
            // valid non-null `NSString`.
            unsafe {
                let (): () = msg_send![
                    obj,
                    yieldActivationToApplicationWithBundleIdentifier: bundle_identifier.as_objc_ptr()
                ];
            }
            true
        } else {
            false
        }
    }

    /// Cooperatively yields activation to `application` using
    /// `-[NSApplication yieldActivationToApplication:]` (macOS 14+).
    /// Returns `true` when the selector is available and was invoked.
    #[inline]
    pub fn yield_activation_to_application(&self, application: &NSRunningApplication) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `NSApplication` and `application` is a valid `NSRunningApplication`.
        if unsafe { responds_to(obj, sel!(yieldActivationToApplication:)) } {
            // SAFETY: Verified above that `obj` responds to `yieldActivationToApplication:`.
            unsafe {
                let (): () = msg_send![obj, yieldActivationToApplication: application.as_objc_ptr()];
            }
            true
        } else {
            false
        }
    }

    /// Hides the application's windows (`hide:`).
    #[inline]
    pub fn hide(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or a valid object.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), hide: opt_ptr(sender)];
        }
    }

    /// Hides all other applications (`hideOtherApplications:`).
    #[inline]
    pub fn hide_other_applications(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or a valid object.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), hideOtherApplications: opt_ptr(sender)];
        }
    }

    /// Unhides the application (`unhide:`).
    #[inline]
    pub fn unhide(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or a valid object.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), unhide: opt_ptr(sender)];
        }
    }

    /// Completes launch initialization without entering [`Self::run`].
    #[inline]
    pub fn finish_launching(&self) {
        // SAFETY: `self` is a valid `NSApplication`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), finishLaunching];
        }
    }

    /// Starts AppKit's main event loop (`run`).
    #[inline]
    pub fn run(&self) {
        // SAFETY: `self` is a valid `NSApplication`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), run];
        }
    }

    /// Returns `true` if the main event loop is currently running (`isRunning`).
    #[inline]
    pub fn is_running(&self) -> bool {
        // SAFETY: `self` is a valid `NSApplication`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isRunning] };
        from_objc_bool(ok)
    }

    /// Stops the main event loop after the current event (`stop:`).
    #[inline]
    pub fn stop(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or a valid object.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), stop: opt_ptr(sender)];
        }
    }

    /// Terminates the application (`terminate:`).
    #[inline]
    pub fn terminate(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or a valid object.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), terminate: opt_ptr(sender)];
        }
    }

    /// Responds to a deferred `applicationShouldTerminate:` request.
    #[inline]
    pub fn reply_to_application_should_terminate(&self, should_terminate: bool) {
        // SAFETY: `self` is a valid `NSApplication`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                replyToApplicationShouldTerminate: objc_bool(should_terminate)
            ];
        }
    }

    /// Returns the current key window, if any.
    #[inline]
    pub fn key_window(&self) -> Option<Retained<NSWindow>> {
        // SAFETY: `self` is a valid `NSApplication`.
        let raw: *mut NSWindow = unsafe { msg_send![self.as_objc_ptr(), keyWindow] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the current main window, if any.
    #[inline]
    pub fn main_window(&self) -> Option<Retained<NSWindow>> {
        // SAFETY: `self` is a valid `NSApplication`.
        let raw: *mut NSWindow = unsafe { msg_send![self.as_objc_ptr(), mainWindow] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the application's windows (`NSArray<NSWindow>`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn windows(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSApplication`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), windows] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("NSApplication.windows returned NULL")
    }

    /// Returns the most recently retrieved event, if any.
    #[inline]
    pub fn current_event(&self) -> Option<Retained<NSEvent>> {
        // SAFETY: `self` is a valid `NSApplication`.
        let raw: *mut NSEvent = unsafe { msg_send![self.as_objc_ptr(), currentEvent] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Posts `event` onto the application's event queue.
    #[inline]
    pub fn post_event(&self, event: &NSEvent, at_start: bool) {
        // SAFETY: `self` and `event` are valid.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                postEvent: event.as_ptr(),
                atStart: objc_bool(at_start)
            ];
        }
    }

    /// Retrieves the next event matching `mask` until `expiration` in `mode`.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn next_event_matching_mask(
        &self,
        mask: NSEventMask,
        expiration: Option<&NSDate>,
        mode: &NSString,
        dequeue: bool,
    ) -> Option<Retained<NSEvent>> {
        // SAFETY: `self`, `mode`, and optional `expiration` are valid.
        let raw: *mut NSEvent = unsafe {
            msg_send![
                self.as_objc_ptr(),
                nextEventMatchingMask: mask,
                untilDate: opt_ptr(expiration),
                inMode: mode.as_objc_ptr(),
                dequeue: objc_bool(dequeue)
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Dispatches `event` to its target (`sendEvent:`).
    #[inline]
    pub fn send_event(&self, event: &NSEvent) {
        // SAFETY: `self` and `event` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), sendEvent: event.as_ptr()];
        }
    }

    /// Sends `update` to each visible window (`updateWindows`).
    #[inline]
    pub fn update_windows(&self) {
        // SAFETY: `self` is a valid `NSApplication`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), updateWindows];
        }
    }

    /// Returns the main menu bar, if set.
    #[inline]
    pub fn main_menu(&self) -> Option<Retained<NSMenu>> {
        // SAFETY: `self` is a valid `NSApplication`.
        let raw: *mut NSMenu = unsafe { msg_send![self.as_objc_ptr(), mainMenu] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets the application's main menu bar.
    #[inline]
    pub fn set_main_menu(&self, menu: Option<&NSMenu>) {
        // SAFETY: `self` is valid; `menu` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMainMenu: opt_ptr(menu)];
        }
    }

    /// Sets the Services submenu (`setServicesMenu:`).
    #[inline]
    pub fn set_services_menu(&self, menu: Option<&NSMenu>) {
        // SAFETY: `self` is valid; `menu` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setServicesMenu: opt_ptr(menu)];
        }
    }

    /// Sets the Window menu (`setWindowsMenu:`).
    #[inline]
    pub fn set_windows_menu(&self, menu: Option<&NSMenu>) {
        // SAFETY: `self` is valid; `menu` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setWindowsMenu: opt_ptr(menu)];
        }
    }

    /// Sets the Help menu (`setHelpMenu:`).
    #[inline]
    pub fn set_help_menu(&self, menu: Option<&NSMenu>) {
        // SAFETY: `self` is valid; `menu` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setHelpMenu: opt_ptr(menu)];
        }
    }

    /// Returns the application's Dock tile (`dockTile`).
    #[inline]
    pub fn dock_tile(&self) -> Retained<NSDockTile> {
        // SAFETY: `self` is a valid `NSApplication`.
        let raw: *mut NSDockTile = unsafe { msg_send![self.as_objc_ptr(), dockTile] };
        // SAFETY: Retains the returned Dock tile.
        unsafe { Retained::retain_raw(raw) }.expect("NSApplication.dockTile returned NULL")
    }

    /// Returns the current application delegate, if set.
    #[inline]
    pub fn delegate(&self) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` is a valid `NSApplication`.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), delegate] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets the application delegate (`setDelegate:`).
    ///
    /// # Safety
    ///
    /// `delegate`, if `Some`, must conform to `NSApplicationDelegate` (its
    /// implemented delegate methods must match AppKit's ABI). `NSApplication`
    /// holds its delegate weakly/unretained, so callers must keep it alive or
    /// clear the delegate before deallocation.
    #[inline]
    pub unsafe fn set_delegate(&self, delegate: Option<&AnyObject>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDelegate: opt_ptr(delegate)];
        }
    }

    /// Returns the explicit appearance override, if set.
    #[inline]
    pub fn appearance(&self) -> Option<Retained<NSAppearance>> {
        // SAFETY: `self` is a valid `NSApplication`.
        let raw: *mut NSAppearance = unsafe { msg_send![self.as_objc_ptr(), appearance] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets (or clears when `None`) the explicit appearance override.
    #[inline]
    pub fn set_appearance(&self, appearance: Option<&NSAppearance>) {
        // SAFETY: `self` is valid; `appearance` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAppearance: opt_ptr(appearance)];
        }
    }

    /// Returns the effective appearance in use by the application.
    #[inline]
    pub fn effective_appearance(&self) -> Retained<NSAppearance> {
        // SAFETY: `self` is a valid `NSApplication`.
        let raw: *mut NSAppearance = unsafe { msg_send![self.as_objc_ptr(), effectiveAppearance] };
        // SAFETY: Retains the returned appearance.
        unsafe { Retained::retain_raw(raw) }
            .expect("NSApplication.effectiveAppearance returned NULL")
    }

    /// Starts a Dock-bounce user-attention request, returning its request ID.
    #[inline]
    pub fn request_user_attention(&self, request_type: NSRequestUserAttentionType) -> NSInteger {
        // SAFETY: `self` is a valid `NSApplication`.
        unsafe { msg_send![self.as_objc_ptr(), requestUserAttention: request_type] }
    }

    /// Cancels a pending user-attention request by ID.
    #[inline]
    pub fn cancel_user_attention_request(&self, request: NSInteger) {
        // SAFETY: `self` is a valid `NSApplication`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), cancelUserAttentionRequest: request];
        }
    }

    /// Shows the standard About panel populated from `options`.
    ///
    /// # Safety
    ///
    /// `options` keys must be `NSAboutPanelOptionKey` strings and values must
    /// match AppKit's expected types (`NSString`, `NSAttributedString`, or `NSImage`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn order_front_standard_about_panel_with_options(&self, options: &NSDictionary) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                orderFrontStandardAboutPanelWithOptions: options.as_ptr()
            ];
        }
    }

    /// Returns the current application icon image, if any.
    #[inline]
    pub fn application_icon_image(&self) -> Option<Retained<NSImage>> {
        // SAFETY: `self` is a valid `NSApplication`.
        let raw: *mut NSImage = unsafe { msg_send![self.as_objc_ptr(), applicationIconImage] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets the application icon image (`None` restores the bundle default).
    #[inline]
    pub fn set_application_icon_image(&self, image: Option<&NSImage>) {
        // SAFETY: `self` is valid; `image` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setApplicationIconImage: opt_ptr(image)];
        }
    }
}

impl NSDockTile {
    /// Returns the current badge label string, if set.
    #[inline]
    pub fn badge_label(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSDockTile`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), badgeLabel] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Sets (or clears when `None`) the Dock badge label string.
    #[inline]
    pub fn set_badge_label(&self, label: Option<&NSString>) {
        // SAFETY: `self` is valid; `label` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBadgeLabel: opt_ns_str(label)];
        }
    }

    /// Redraws the Dock tile immediately (`display`).
    #[inline]
    pub fn display(&self) {
        // SAFETY: `self` is a valid `NSDockTile`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), display];
        }
    }
}
