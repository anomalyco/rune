//! Objective-C wrappers for [`NSCoder`], [`NSKeyedArchiver`],
//! [`NSKeyedUnarchiver`], and [`NSJSONSerialization`].

use core::ptr;

use crate::cf::NSString;
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, from_objc_bool, objc_bool};
use crate::{class, msg_send};

use super::sys::{
    FoundationResult, NSCoder, NSData, NSError, NSJSONSerialization, NSKeyedArchiver,
    NSKeyedUnarchiver, finish_autoreleased_err, finish_retained_err,
};
use super::types::{NSDecodingFailurePolicy, NSJSONWritingOptions};

impl NSCoder {
    /// Returns `true` if this coder requires `NSSecureCoding`.
    #[inline]
    pub fn requires_secure_coding(&self) -> bool {
        // SAFETY: `self` is a valid `NSCoder`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), requiresSecureCoding] };
        from_objc_bool(ok)
    }

    /// Returns the coder's current decoding failure policy.
    #[inline]
    pub fn decoding_failure_policy(&self) -> NSDecodingFailurePolicy {
        // SAFETY: `self` is a valid `NSCoder`.
        unsafe { msg_send![self.as_objc_ptr(), decodingFailurePolicy] }
    }

    /// Returns `true` if an encoded value is present for `key`.
    #[inline]
    pub fn contains_value_for_key(&self, key: &NSString) -> bool {
        // SAFETY: `self` and `key` are valid.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), containsValueForKey: key.as_objc_ptr()] };
        from_objc_bool(ok)
    }
}

impl NSKeyedArchiver {
    /// Creates a new archiver (`initRequiringSecureCoding:`).
    #[inline]
    pub fn new_requiring_secure_coding(requires_secure_coding: bool) -> Retained<Self> {
        let cls = class!(NSKeyedArchiver);
        // SAFETY: `alloc` + `initRequiringSecureCoding:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initRequiringSecureCoding: objc_bool(requires_secure_coding)]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSKeyedArchiver.initRequiringSecureCoding: failed")
    }

    /// Sets (or clears when `None`) the archiver's `NSKeyedArchiverDelegate`.
    ///
    /// # Safety
    ///
    /// `delegate` is not retained (weak/unretained) and must conform to
    /// `NSKeyedArchiverDelegate` if `Some`. Clear it to `None` before dropping
    /// a non-weak-compatible delegate.
    #[inline]
    pub unsafe fn set_delegate(&self, delegate: Option<&AnyObject>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDelegate: opt_ptr(delegate)];
        }
    }

    /// Finalizes encoding (`-[NSKeyedArchiver finishEncoding]`).
    #[inline]
    pub fn finish_encoding(&self) {
        // SAFETY: `self` is a valid `NSKeyedArchiver`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), finishEncoding];
        }
    }

    /// Returns the retained encoded archive bytes (`-[NSKeyedArchiver encodedData]`).
    #[inline]
    pub fn encoded_data(&self) -> Retained<NSData> {
        // SAFETY: `self` is a valid `NSKeyedArchiver`.
        let raw: *mut NSData = unsafe { msg_send![self.as_objc_ptr(), encodedData] };
        // SAFETY: Retains the returned `NSData`.
        unsafe { Retained::retain_raw(raw) }.expect("NSKeyedArchiver.encodedData returned NULL")
    }
}

impl NSKeyedUnarchiver {
    /// Creates an unarchiver reading from `data` (`initForReadingFromData:error:`).
    #[inline]
    pub fn for_reading_from_data(data: &NSData) -> FoundationResult<Retained<Self>> {
        let cls = class!(NSKeyedUnarchiver);
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: `alloc` + `initForReadingFromData:error:` returns `+1` or null with autoreleased `err`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initForReadingFromData: data.as_ptr(), error: &raw mut err]
        };
        // SAFETY: `raw` is `+1` retained when non-null; `err` is `+0` autoreleased.
        unsafe { finish_retained_err(raw, err) }
    }

    /// Sets the decoding failure policy (`-[NSKeyedUnarchiver setDecodingFailurePolicy:]`).
    #[inline]
    pub fn set_decoding_failure_policy(&self, policy: NSDecodingFailurePolicy) {
        // SAFETY: `self` is a valid `NSKeyedUnarchiver`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDecodingFailurePolicy: policy];
        }
    }

    /// Finishes decoding (`-[NSKeyedUnarchiver finishDecoding]`).
    #[inline]
    pub fn finish_decoding(&self) {
        // SAFETY: `self` is a valid `NSKeyedUnarchiver`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), finishDecoding];
        }
    }
}

impl NSJSONSerialization {
    /// Returns `true` if `obj` can be serialized to JSON without throwing.
    ///
    /// # Safety
    ///
    /// `obj` must be a valid Objective-C object graph with no dangling pointers.
    #[inline]
    pub unsafe fn is_valid_json_object(obj: &AnyObject) -> bool {
        let cls = class!(NSJSONSerialization);
        // SAFETY: Forwarded from caller.
        let ok: BOOL = unsafe { msg_send![cls, isValidJSONObject: ptr::from_ref(obj)] };
        from_objc_bool(ok)
    }

    /// Serializes `obj` into UTF-8 JSON bytes (`dataWithJSONObject:options:error:`).
    ///
    /// # Safety
    ///
    /// `obj` must satisfy [`Self::is_valid_json_object`] (or be a valid JSON
    /// fragment when [`NSJSONWritingOptions::FragmentsAllowed`] is set);
    /// otherwise Foundation throws `NSInvalidArgumentException`.
    #[inline]
    pub unsafe fn data_with_json_object(
        obj: &AnyObject,
        options: NSJSONWritingOptions,
    ) -> FoundationResult<Retained<NSData>> {
        let cls = class!(NSJSONSerialization);
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: Forwarded from caller; returns `+0` autoreleased `NSData` or sets `err`.
        let raw: *mut NSData = unsafe {
            msg_send![
                cls,
                dataWithJSONObject: ptr::from_ref(obj),
                options: options,
                error: &raw mut err
            ]
        };
        // SAFETY: Both `raw` and `err` are `+0` autoreleased.
        unsafe { finish_autoreleased_err(raw, err) }
    }
}
