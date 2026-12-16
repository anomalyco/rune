//! Objective-C wrappers for [`NSObject`] and [`NSNull`].

use core::ffi::c_void;
use core::ptr;

use crate::cf::NSString;
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, Class, NSUInteger, Sel, from_objc_bool};
use crate::{class, msg_send};

use super::sys::{NSNull, NSObject};
use super::types::{NSKeyValueObservingOptions, NSTimeInterval};

impl NSObject {
    /// Returns `true` if the receiver responds to `selector`.
    #[inline]
    pub fn responds_to_selector(&self, selector: Sel) -> bool {
        // SAFETY: `self` is a valid `NSObject`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), respondsToSelector: selector] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the receiver is an instance of `cls` or a subclass.
    #[inline]
    pub fn is_kind_of_class(&self, cls: &Class) -> bool {
        // SAFETY: `self` is valid and `cls` is a valid registered `Class`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isKindOfClass: ptr::from_ref(cls)] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the receiver equals `other` (`-[NSObject isEqual:]`).
    #[inline]
    pub fn is_equal(&self, other: Option<&AnyObject>) -> bool {
        // SAFETY: `self` is valid; `other` is null or a valid Objective-C object.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isEqual: opt_ptr(other)] };
        from_objc_bool(ok)
    }

    /// Returns the object's Objective-C hash (`-[NSObject hash]`).
    #[inline]
    pub fn hash(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `NSObject`.
        unsafe { msg_send![self.as_objc_ptr(), hash] }
    }

    /// Returns the retained textual description (`-[NSObject description]`).
    #[inline]
    pub fn description(&self) -> NSString {
        // SAFETY: `self` is a valid `NSObject`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), description] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSObject.description returned NULL")
    }

    /// Returns the runtime class descriptor reported by `-[NSObject class]`.
    #[inline]
    pub fn objc_class(&self) -> Option<&'static Class> {
        // SAFETY: `self` is a valid `NSObject`.
        let raw: *const Class = unsafe { msg_send![self.as_objc_ptr(), class] };
        // SAFETY: Objective-C class objects returned by `-class` are process-global.
        unsafe { raw.as_ref() }
    }

    /// Returns a `+1` retained copy via `-[NSObject copy]`.
    ///
    /// # Safety
    ///
    /// The receiver must conform to `NSCopying`; otherwise Objective-C throws
    /// `NSInvalidArgumentException`.
    #[inline]
    pub unsafe fn copy(&self) -> Retained<AnyObject> {
        // SAFETY: `self` is valid; caller guarantees `NSCopying` conformance.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), copy] };
        // SAFETY: `raw` is `+1` retained per the `copy` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSObject.copy returned NULL")
    }

    /// Registers `observer` for Key-Value Observing notifications on `key_path`.
    ///
    /// # Safety
    ///
    /// - `observer` must implement `observeValueForKeyPath:ofObject:change:context:`.
    /// - KVO does not retain `observer`; callers must remove the observer
    ///   before either `self` or `observer` is deallocated.
    /// - `context` must remain valid (or be used solely as an opaque tag) for
    ///   as long as the observation is active.
    #[inline]
    pub unsafe fn add_observer_for_key_path(
        &self,
        observer: &AnyObject,
        key_path: &NSString,
        options: NSKeyValueObservingOptions,
        context: *mut c_void,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                addObserver: ptr::from_ref(observer),
                forKeyPath: key_path.as_objc_ptr(),
                options: options,
                context: context
            ];
        }
    }

    /// Removes a KVO observer registered for `key_path`.
    ///
    /// # Safety
    ///
    /// `observer` must currently be registered on `self` for `key_path`;
    /// otherwise Foundation throws `NSRangeException`.
    #[inline]
    pub unsafe fn remove_observer_for_key_path(&self, observer: &AnyObject, key_path: &NSString) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                removeObserver: ptr::from_ref(observer),
                forKeyPath: key_path.as_objc_ptr()
            ];
        }
    }

    /// Removes a KVO observer registered for `key_path` and `context`.
    ///
    /// # Safety
    ///
    /// `observer` must currently be registered on `self` for `key_path` and
    /// `context`; otherwise Foundation throws `NSRangeException`.
    #[inline]
    pub unsafe fn remove_observer_for_key_path_context(
        &self,
        observer: &AnyObject,
        key_path: &NSString,
        context: *mut c_void,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                removeObserver: ptr::from_ref(observer),
                forKeyPath: key_path.as_objc_ptr(),
                context: context
            ];
        }
    }

    /// Schedules `selector` to be sent to `self` with `object` on the current
    /// thread's run loop after `delay` seconds.
    ///
    /// # Safety
    ///
    /// `self` must respond to `selector` with a signature taking zero arguments
    /// or one Objective-C object argument compatible with `object`, returning `void`.
    #[inline]
    pub unsafe fn perform_selector_with_object_after_delay(
        &self,
        selector: Sel,
        object: Option<&AnyObject>,
        delay: NSTimeInterval,
    ) {
        // SAFETY: Forwarded from caller; Foundation retains `self` and `object` until firing.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                performSelector: selector,
                withObject: opt_ptr(object),
                afterDelay: delay
            ];
        }
    }

    /// Cancels previously scheduled delayed perform requests matching `target`,
    /// `selector`, and `object`.
    ///
    /// # Safety
    ///
    /// `target` must be a valid Objective-C object; `object` must be `None` or
    /// valid for equality comparison against queued requests.
    #[inline]
    pub unsafe fn cancel_previous_perform_requests(
        target: &AnyObject,
        selector: Sel,
        object: Option<&AnyObject>,
    ) {
        let cls = class!(NSObject);
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                cls,
                cancelPreviousPerformRequestsWithTarget: ptr::from_ref(target),
                selector: selector,
                object: opt_ptr(object)
            ];
        }
    }
}

impl NSNull {
    /// Returns the retained singleton `+[NSNull null]` instance.
    #[inline]
    pub fn null() -> Retained<Self> {
        let cls = class!(NSNull);
        // SAFETY: `+[NSNull null]` returns the process-lifetime singleton.
        let raw: *mut Self = unsafe { msg_send![cls, null] };
        // SAFETY: Retains the singleton pointer.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSNull null] returned NULL")
    }
}
