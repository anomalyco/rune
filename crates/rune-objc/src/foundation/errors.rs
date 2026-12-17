//! Objective-C wrapper for [`NSError`].

use crate::cf::NSString;
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{AnyObject, NSInteger};
use crate::{class, msg_send};

use super::sys::{NSDictionary, NSError};

impl NSError {
    /// Creates an `NSError` with `domain`, `code`, and optional `user_info`.
    ///
    /// # Safety
    ///
    /// If `user_info` is `Some`, its keys must be `NSString` instances and its
    /// values must be valid Objective-C objects matching Foundation's error
    /// user-info keys (such as `NSLocalizedDescriptionKey`).
    #[inline]
    pub unsafe fn with_domain_code_user_info(
        domain: &NSString,
        code: NSInteger,
        user_info: Option<&NSDictionary>,
    ) -> Retained<Self> {
        let cls = class!(NSError);
        // SAFETY: `alloc` + `initWithDomain:code:userInfo:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithDomain: domain.as_objc_ptr(),
                code: code,
                userInfo: opt_ptr(user_info)
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSError.initWithDomain:code:userInfo: failed")
    }

    /// Returns the retained error domain string.
    #[inline]
    pub fn domain(&self) -> NSString {
        // SAFETY: `self` is a valid `NSError`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), domain] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSError.domain returned NULL")
    }

    /// Returns the numeric error code.
    #[inline]
    pub fn code(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSError`.
        unsafe { msg_send![self.as_objc_ptr(), code] }
    }

    /// Returns the retained `userInfo` dictionary.
    #[inline]
    pub fn user_info(&self) -> Retained<NSDictionary> {
        // SAFETY: `self` is a valid `NSError`.
        let raw: *mut NSDictionary = unsafe { msg_send![self.as_objc_ptr(), userInfo] };
        // SAFETY: Retains the returned dictionary.
        unsafe { Retained::retain_raw(raw) }.expect("NSError.userInfo returned NULL")
    }

    /// Returns the retained localized error description.
    #[inline]
    pub fn localized_description(&self) -> NSString {
        // SAFETY: `self` is a valid `NSError`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), localizedDescription] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSError.localizedDescription returned NULL")
    }

    /// Returns the retained localized failure reason, if any.
    #[inline]
    pub fn localized_failure_reason(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSError`.
        let raw: *const AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), localizedFailureReason] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the retained localized recovery suggestion, if any.
    #[inline]
    pub fn localized_recovery_suggestion(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSError`.
        let raw: *const AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), localizedRecoverySuggestion] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }
}
