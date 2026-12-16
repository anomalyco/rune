//! Objective-C wrappers for [`NSNotification`], [`NSNotificationCenter`], and
//! [`NSOperationQueue`].

use core::ptr;

use crate::cf::NSString;
use crate::macros::{opt_ns_str, opt_ptr};
use crate::retained::Retained;
use crate::runtime::{AnyObject, Sel};
use crate::{class, msg_send};

use super::sys::{NSDictionary, NSNotification, NSNotificationCenter, NSOperationQueue};
use super::types::{NSNotificationBlock, NSOperationBlock};

impl NSNotification {
    /// Returns the retained notification name.
    #[inline]
    pub fn name(&self) -> NSString {
        // SAFETY: `self` is a valid `NSNotification`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), name] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSNotification.name returned NULL")
    }

    /// Returns the retained posting object, if any.
    #[inline]
    pub fn object(&self) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` is a valid `NSNotification`.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), object] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the retained `userInfo` dictionary, if any.
    #[inline]
    pub fn user_info(&self) -> Option<Retained<NSDictionary>> {
        // SAFETY: `self` is a valid `NSNotification`.
        let raw: *mut NSDictionary = unsafe { msg_send![self.as_objc_ptr(), userInfo] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl NSNotificationCenter {
    /// Returns the retained process-default `NSNotificationCenter`.
    #[inline]
    pub fn default_center() -> Retained<Self> {
        let cls = class!(NSNotificationCenter);
        // SAFETY: `+[NSNotificationCenter defaultCenter]` returns a process singleton.
        let raw: *mut Self = unsafe { msg_send![cls, defaultCenter] };
        // SAFETY: Retains the singleton pointer.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSNotificationCenter defaultCenter] returned NULL")
    }

    /// Registers `observer` to receive notifications via `selector`.
    ///
    /// # Safety
    ///
    /// - `observer` must respond to `selector` with signature
    ///   `void (NSNotification *)`.
    /// - Callers should unregister `observer` via [`Self::remove_observer`]
    ///   before relying on delivery stopping (and before deallocation if
    ///   `observer` does not support zeroing weak references).
    #[inline]
    pub unsafe fn add_observer_selector(
        &self,
        observer: &AnyObject,
        selector: Sel,
        name: Option<&NSString>,
        object: Option<&AnyObject>,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                addObserver: ptr::from_ref(observer),
                selector: selector,
                name: opt_ns_str(name),
                object: opt_ptr(object)
            ];
        }
    }

    /// Registers `block` to observe matching notifications and returns the
    /// retained opaque observer token (pass it to [`Self::remove_observer`] to
    /// unregister).
    ///
    /// # Safety
    ///
    /// - Foundation copies `block` and may invoke it asynchronously on `queue`
    ///   (or on any thread that posts the notification when `queue` is `None`),
    ///   potentially concurrently. All captured Rust state must be `'static` and
    ///   thread-safe (`Send` + `Sync` as accessed).
    /// - Callers must pass the returned token to [`Self::remove_observer`] when
    ///   done; dropping the token alone does not unregister the observer.
    #[inline]
    pub unsafe fn add_observer_for_name(
        &self,
        name: Option<&NSString>,
        object: Option<&AnyObject>,
        queue: Option<&NSOperationQueue>,
        block: &NSNotificationBlock,
    ) -> Retained<AnyObject> {
        // SAFETY: Forwarded from caller; returns a `+0` autoreleased/borrowed token.
        let raw: *mut AnyObject = unsafe {
            msg_send![
                self.as_objc_ptr(),
                addObserverForName: opt_ns_str(name),
                object: opt_ptr(object),
                queue: opt_ptr(queue),
                usingBlock: block.as_ptr()
            ]
        };
        // SAFETY: Retains the returned opaque observer token.
        unsafe { Retained::retain_raw(raw) }
            .expect("NSNotificationCenter.addObserverForName:... returned NULL")
    }

    /// Unregisters all observations for `observer` (or an observer token).
    #[inline]
    pub fn remove_observer(&self, observer: &AnyObject) {
        // SAFETY: `self` and `observer` are valid Objective-C objects.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeObserver: ptr::from_ref(observer)];
        }
    }

    /// Unregisters matching observations for `observer`, `name`, and `object`.
    #[inline]
    pub fn remove_observer_name_object(
        &self,
        observer: &AnyObject,
        name: Option<&NSString>,
        object: Option<&AnyObject>,
    ) {
        // SAFETY: `self` and `observer` are valid; `name` and `object` are null or valid.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                removeObserver: ptr::from_ref(observer),
                name: opt_ns_str(name),
                object: opt_ptr(object)
            ];
        }
    }

    /// Synchronously posts a notification with `name`, optional `object`, and
    /// optional `user_info`.
    ///
    /// # Safety
    ///
    /// If `user_info` is `Some`, its entries must match what registered
    /// observers for `name` expect.
    #[inline]
    pub unsafe fn post_notification_name(
        &self,
        name: &NSString,
        object: Option<&AnyObject>,
        user_info: Option<&NSDictionary>,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                postNotificationName: name.as_objc_ptr(),
                object: opt_ptr(object),
                userInfo: opt_ptr(user_info)
            ];
        }
    }
}

impl NSOperationQueue {
    /// Returns the retained operation queue associated with the main thread.
    #[inline]
    pub fn main_queue() -> Retained<Self> {
        let cls = class!(NSOperationQueue);
        // SAFETY: `+[NSOperationQueue mainQueue]` returns a process singleton.
        let raw: *mut Self = unsafe { msg_send![cls, mainQueue] };
        // SAFETY: Retains the singleton pointer.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSOperationQueue mainQueue] returned NULL")
    }

    /// Returns the retained operation queue executing the current operation, if any.
    #[inline]
    pub fn current_queue() -> Option<Retained<Self>> {
        let cls = class!(NSOperationQueue);
        // SAFETY: `+[NSOperationQueue currentQueue]` returns a nullable queue.
        let raw: *mut Self = unsafe { msg_send![cls, currentQueue] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Enqueues `block` for asynchronous execution on this queue.
    ///
    /// # Safety
    ///
    /// Foundation copies `block` and executes it asynchronously on a queue
    /// thread (possibly concurrently with other operations on a concurrent
    /// queue). All captured Rust state must be `'static` and thread-safe
    /// (`Send` + `Sync` as accessed).
    #[inline]
    pub unsafe fn add_operation_with_block(&self, block: &NSOperationBlock) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addOperationWithBlock: block.as_ptr()];
        }
    }
}
