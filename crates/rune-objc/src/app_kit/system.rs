//! Objective-C wrappers for [`NSRunningApplication`], [`NSWorkspace`],
//! [`NSWorkspaceOpenConfiguration`], and [`NSHapticFeedbackManager`].

use core::ffi::c_int;

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::{NSArray, NSNotificationCenter, NSURL};
#[cfg(feature = "foundation")]
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::macros::responds_to;
use crate::runtime::{AnyObject, BOOL, NSUInteger, from_objc_bool, objc_bool};
use crate::{class, msg_send, sel};

use super::enums::{
    NSApplicationActivationPolicy, NSHapticFeedbackPattern, NSHapticFeedbackPerformanceTime,
};
use super::sys::{
    NSHapticFeedbackManager, NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration,
};
#[cfg(feature = "foundation")]
use super::types::NSWorkspaceOpenCompletion;

impl NSRunningApplication {
    /// Returns the running-application handle for the current process.
    #[inline]
    pub fn current_application() -> Retained<Self> {
        let cls = class!(NSRunningApplication);
        // SAFETY: `+[NSRunningApplication currentApplication]` is thread-safe and non-null.
        let raw: *mut Self = unsafe { msg_send![cls, currentApplication] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSRunningApplication currentApplication] returned NULL")
    }

    /// Looks up the running application for POSIX `pid`, if any.
    #[inline]
    pub fn with_process_identifier(pid: c_int) -> Option<Retained<Self>> {
        let cls = class!(NSRunningApplication);
        // SAFETY: Standard thread-safe lookup by `pid_t`.
        let raw: *mut Self =
            unsafe { msg_send![cls, runningApplicationWithProcessIdentifier: pid] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns all running applications matching `bundle_identifier`.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn with_bundle_identifier(bundle_identifier: &NSString) -> Retained<NSArray> {
        let cls = class!(NSRunningApplication);
        // SAFETY: `bundle_identifier` is a valid `NSString`.
        let raw: *mut NSArray = unsafe {
            msg_send![
                cls,
                runningApplicationsWithBundleIdentifier: bundle_identifier.as_objc_ptr()
            ]
        };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect(
            "+[NSRunningApplication runningApplicationsWithBundleIdentifier:] returned NULL",
        )
    }

    /// Returns `true` if the application currently has OS focus (`isActive`).
    #[inline]
    pub fn is_active(&self) -> bool {
        // SAFETY: `self` is a valid `NSRunningApplication`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isActive] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the application has terminated (`isTerminated`).
    #[inline]
    pub fn is_terminated(&self) -> bool {
        // SAFETY: `self` is a valid `NSRunningApplication`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isTerminated] };
        from_objc_bool(ok)
    }

    /// Returns the POSIX process identifier (`pid_t`).
    #[inline]
    pub fn process_identifier(&self) -> c_int {
        // SAFETY: `self` is a valid `NSRunningApplication`.
        unsafe { msg_send![self.as_objc_ptr(), processIdentifier] }
    }

    /// Returns the application's bundle identifier, if bundled.
    #[inline]
    pub fn bundle_identifier(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSRunningApplication`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), bundleIdentifier] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the application's bundle URL, if bundled.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn bundle_url(&self) -> Option<Retained<NSURL>> {
        // SAFETY: `self` is a valid `NSRunningApplication`.
        let raw: *mut NSURL = unsafe { msg_send![self.as_objc_ptr(), bundleURL] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the application's activation policy.
    #[inline]
    pub fn activation_policy(&self) -> NSApplicationActivationPolicy {
        // SAFETY: `self` is a valid `NSRunningApplication`.
        unsafe { msg_send![self.as_objc_ptr(), activationPolicy] }
    }

    /// Requests activation using `-[NSRunningApplication activateWithOptions:]`.
    #[inline]
    pub fn activate_with_options(&self, options: NSUInteger) -> bool {
        // SAFETY: `self` is a valid `NSRunningApplication`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), activateWithOptions: options] };
        from_objc_bool(ok)
    }

    /// Cooperatively activates this application using `application`'s yielded activation via
    /// `-[NSRunningApplication activateFromApplication:options:]` (macOS 14+), falling back to
    /// [`Self::activate_with_options`] on older macOS releases.
    #[inline]
    pub fn activate_from_application(
        &self,
        application: &NSRunningApplication,
        options: NSUInteger,
    ) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` and `application` are valid `NSRunningApplication` instances.
        if unsafe { responds_to(obj, sel!(activateFromApplication:options:)) } {
            // SAFETY: Verified above that `obj` responds to `activateFromApplication:options:`.
            let ok: BOOL = unsafe {
                msg_send![
                    obj,
                    activateFromApplication: application.as_objc_ptr(),
                    options: options
                ]
            };
            from_objc_bool(ok)
        } else {
            self.activate_with_options(options)
        }
    }
}

impl NSWorkspace {
    /// Returns the shared `NSWorkspace` singleton (`+[NSWorkspace sharedWorkspace]`).
    #[inline]
    pub fn shared_workspace() -> Retained<Self> {
        let cls = class!(NSWorkspace);
        // SAFETY: `+[NSWorkspace sharedWorkspace]` returns the process singleton.
        let raw: *mut Self = unsafe { msg_send![cls, sharedWorkspace] };
        // SAFETY: Retains the returned singleton.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSWorkspace sharedWorkspace] returned NULL")
    }

    /// Opens `url` using the default handler (`openURL:`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn open_url(&self, url: &NSURL) -> bool {
        // SAFETY: Both `self` and `url` are valid.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), openURL: url.as_ptr()] };
        from_objc_bool(ok)
    }

    /// Opens `url` asynchronously with `configuration` and optional `completion_handler`.
    ///
    /// # Safety
    ///
    /// If `completion_handler` is `Some`, AppKit copies and invokes it
    /// asynchronously on an arbitrary queue; captured state must be `'static`
    /// and thread-safe.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn open_url_with_configuration(
        &self,
        url: &NSURL,
        configuration: &NSWorkspaceOpenConfiguration,
        completion_handler: Option<&NSWorkspaceOpenCompletion>,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                openURL: url.as_ptr(),
                configuration: configuration.as_ptr(),
                completionHandler: opt_ptr(completion_handler)
            ];
        }
    }

    /// Opens `urls` (`NSArray<NSURL>`) with the application at `application_url`.
    ///
    /// # Safety
    ///
    /// Every element of `urls` must be a valid `NSURL`. Same block-lifetime
    /// contract on `completion_handler` as [`Self::open_url_with_configuration`].
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn open_urls_with_application(
        &self,
        urls: &NSArray,
        application_url: &NSURL,
        configuration: &NSWorkspaceOpenConfiguration,
        completion_handler: Option<&NSWorkspaceOpenCompletion>,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                openURLs: urls.as_ptr(),
                withApplicationAtURL: application_url.as_ptr(),
                configuration: configuration.as_ptr(),
                completionHandler: opt_ptr(completion_handler)
            ];
        }
    }

    /// Launches the application bundle at `application_url`.
    ///
    /// # Safety
    ///
    /// Same block-lifetime contract on `completion_handler` as
    /// [`Self::open_url_with_configuration`].
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn open_application_at_url(
        &self,
        application_url: &NSURL,
        configuration: &NSWorkspaceOpenConfiguration,
        completion_handler: Option<&NSWorkspaceOpenCompletion>,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                openApplicationAtURL: application_url.as_ptr(),
                configuration: configuration.as_ptr(),
                completionHandler: opt_ptr(completion_handler)
            ];
        }
    }

    /// Reveals and selects `urls` (`NSArray<NSURL>`) in Finder.
    ///
    /// # Safety
    ///
    /// Every element of `urls` must be a valid `NSURL`.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn activate_file_viewer_selecting_urls(&self, urls: &NSArray) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), activateFileViewerSelectingURLs: urls.as_ptr()];
        }
    }

    /// Returns the workspace's notification center (`notificationCenter`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn notification_center(&self) -> Retained<NSNotificationCenter> {
        // SAFETY: `self` is a valid `NSWorkspace`.
        let raw: *mut NSNotificationCenter =
            unsafe { msg_send![self.as_objc_ptr(), notificationCenter] };
        // SAFETY: Retains the returned notification center.
        unsafe { Retained::retain_raw(raw) }.expect("NSWorkspace.notificationCenter returned NULL")
    }

    /// Returns `true` if Increase Contrast is enabled in Accessibility settings.
    #[inline]
    pub fn accessibility_display_should_increase_contrast(&self) -> bool {
        // SAFETY: `self` is a valid `NSWorkspace`.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                accessibilityDisplayShouldIncreaseContrast
            ]
        };
        from_objc_bool(ok)
    }

    /// Returns `true` if Reduce Motion is enabled in Accessibility settings.
    #[inline]
    pub fn accessibility_display_should_reduce_motion(&self) -> bool {
        // SAFETY: `self` is a valid `NSWorkspace`.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), accessibilityDisplayShouldReduceMotion] };
        from_objc_bool(ok)
    }

    /// Returns `true` if Reduce Transparency is enabled in Accessibility settings.
    #[inline]
    pub fn accessibility_display_should_reduce_transparency(&self) -> bool {
        // SAFETY: `self` is a valid `NSWorkspace`.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                accessibilityDisplayShouldReduceTransparency
            ]
        };
        from_objc_bool(ok)
    }
}

impl NSWorkspaceOpenConfiguration {
    /// Creates a default `NSWorkspaceOpenConfiguration` (`configuration`).
    #[inline]
    pub fn configuration() -> Retained<Self> {
        let cls = class!(NSWorkspaceOpenConfiguration);
        // SAFETY: `+[NSWorkspaceOpenConfiguration configuration]` returns a non-null instance.
        let raw: *mut Self = unsafe { msg_send![cls, configuration] };
        // SAFETY: Retains the returned configuration.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSWorkspaceOpenConfiguration configuration] returned NULL")
    }

    /// Sets whether the opened application is activated (`setActivates:`).
    #[inline]
    pub fn set_activates(&self, activates: bool) {
        // SAFETY: `self` is a valid `NSWorkspaceOpenConfiguration`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setActivates: objc_bool(activates)];
        }
    }

    /// Sets whether a new application instance should be launched.
    #[inline]
    pub fn set_creates_new_application_instance(&self, creates_new: bool) {
        // SAFETY: `self` is a valid `NSWorkspaceOpenConfiguration`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setCreatesNewApplicationInstance: objc_bool(creates_new)
            ];
        }
    }

    /// Sets the command-line arguments passed when launching a new application instance
    /// (`setArguments:`).
    ///
    /// # Safety
    ///
    /// Every element of `arguments` must be a valid `NSString`.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn set_arguments(&self, arguments: &NSArray) {
        // SAFETY: `self` is a valid `NSWorkspaceOpenConfiguration` and caller guarantees `arguments`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setArguments: arguments.as_ptr()];
        }
    }
}

impl NSHapticFeedbackManager {
    /// Returns the default `id<NSHapticFeedbackPerformer>`.
    #[inline]
    pub fn default_performer() -> Retained<AnyObject> {
        let cls = class!(NSHapticFeedbackManager);
        // SAFETY: `+[NSHapticFeedbackManager defaultPerformer]` returns a non-null performer.
        let raw: *mut AnyObject = unsafe { msg_send![cls, defaultPerformer] };
        // SAFETY: Retains the returned performer.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSHapticFeedbackManager defaultPerformer] returned NULL")
    }

    /// Triggers `pattern` at `performance_time` on [`Self::default_performer`].
    #[inline]
    pub fn perform(
        pattern: NSHapticFeedbackPattern,
        performance_time: NSHapticFeedbackPerformanceTime,
    ) {
        let performer = Self::default_performer();
        // SAFETY: `performer` conforms to `NSHapticFeedbackPerformer`.
        unsafe {
            let (): () = msg_send![
                performer.as_ptr(),
                performFeedbackPattern: pattern,
                performanceTime: performance_time
            ];
        }
    }
}
