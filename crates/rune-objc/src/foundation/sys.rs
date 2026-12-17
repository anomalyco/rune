//! Opaque `Foundation` Objective-C class wrappers, inheritance chains, global
//! string constants, and error-out helpers.

#![allow(non_upper_case_globals)]

use crate::retained::Retained;
use crate::runtime::AnyObject;

/// Result alias for `Foundation` methods following the Objective-C `NSError **` convention.
pub type FoundationResult<T> = Result<T, Option<Retained<NSError>>>;

/// Converts a `+1` retained pointer plus autoreleased `NSError *` out-parameter
/// into [`FoundationResult`].
///
/// # Safety
///
/// If `raw` is non-null, it must be `+1` retained of type `T`. Otherwise, if
/// `err` is non-null, it must be a valid autoreleased Objective-C `NSError *`.
#[inline]
pub(super) unsafe fn finish_retained_err<T>(
    raw: *mut T,
    err: *mut NSError,
) -> FoundationResult<Retained<T>> {
    // SAFETY: Caller guarantees `raw` is null or a `+1` owned `T`.
    if let Some(obj) = unsafe { Retained::from_retained(raw) } {
        Ok(obj)
    } else {
        // SAFETY: Caller guarantees `err` is null or a valid autoreleased `NSError *`.
        Err(unsafe { Retained::retain_raw(err) })
    }
}

/// Converts a `+0` autoreleased/borrowed pointer plus autoreleased `NSError *`
/// out-parameter into [`FoundationResult`].
///
/// # Safety
///
/// If `raw` is non-null, it must be a valid Objective-C object pointer of type
/// `T`. Otherwise, if `err` is non-null, it must be a valid autoreleased
/// Objective-C `NSError *`.
#[inline]
pub(super) unsafe fn finish_autoreleased_err<T>(
    raw: *mut T,
    err: *mut NSError,
) -> FoundationResult<Retained<T>> {
    // SAFETY: Caller guarantees `raw` is null or a valid Objective-C `T`.
    if let Some(obj) = unsafe { Retained::retain_raw(raw) } {
        Ok(obj)
    } else {
        // SAFETY: Caller guarantees `err` is null or a valid autoreleased `NSError *`.
        Err(unsafe { Retained::retain_raw(err) })
    }
}

define_objc_type! {
    /// Opaque root `NSObject` instance.
    pub struct NSObject;
}
define_objc_type! {
    /// Opaque `NSNull` singleton instance.
    pub struct NSNull;
}
define_objc_type! {
    /// Opaque `NSValue` wrapper instance.
    pub struct NSValue;
}
define_objc_type! {
    /// Opaque `NSNumber` wrapper instance (subclass of [`NSValue`]).
    pub struct NSNumber;
}
define_objc_type! {
    /// Opaque `NSData` byte-buffer instance.
    pub struct NSData;
}
define_objc_type! {
    /// Opaque `NSDate` timestamp instance.
    pub struct NSDate;
}
define_objc_type! {
    /// Opaque `NSError` instance.
    pub struct NSError;
}
define_objc_type! {
    /// Opaque `NSArray` immutable collection instance.
    pub struct NSArray;
}
define_objc_type! {
    /// Opaque `NSMutableArray` collection instance (subclass of [`NSArray`]).
    pub struct NSMutableArray;
}
define_objc_type! {
    /// Opaque `NSDictionary` immutable key-value map instance.
    pub struct NSDictionary;
}
define_objc_type! {
    /// Opaque `NSMutableDictionary` key-value map instance (subclass of [`NSDictionary`]).
    pub struct NSMutableDictionary;
}
define_objc_type! {
    /// Opaque `NSSet` immutable unordered set instance.
    pub struct NSSet;
}
define_objc_type! {
    /// Opaque `NSMutableSet` unordered set instance (subclass of [`NSSet`]).
    pub struct NSMutableSet;
}
define_objc_type! {
    /// Opaque `NSAttributedString` instance.
    pub struct NSAttributedString;
}
define_objc_type! {
    /// Opaque `NSMutableAttributedString` instance (subclass of [`NSAttributedString`]).
    pub struct NSMutableAttributedString;
}
define_objc_type! {
    /// Opaque `NSURL` instance.
    pub struct NSURL;
}
define_objc_type! {
    /// Opaque `NSURLComponents` instance.
    pub struct NSURLComponents;
}
define_objc_type! {
    /// Opaque `NSURLRequest` instance.
    pub struct NSURLRequest;
}
define_objc_type! {
    /// Opaque `NSMutableURLRequest` instance (subclass of [`NSURLRequest`]).
    pub struct NSMutableURLRequest;
}
define_objc_type! {
    /// Opaque `NSURLResponse` instance.
    pub struct NSURLResponse;
}
define_objc_type! {
    /// Opaque `NSHTTPURLResponse` instance (subclass of [`NSURLResponse`]).
    pub struct NSHTTPURLResponse;
}
define_objc_type! {
    /// Opaque `NSURLConnection` class namespace.
    pub struct NSURLConnection;
}
define_objc_type! {
    /// Opaque `NSNotification` instance.
    pub struct NSNotification;
}
define_objc_type! {
    /// Opaque `NSNotificationCenter` instance.
    pub struct NSNotificationCenter;
}
define_objc_type! {
    /// Opaque `NSOperationQueue` instance.
    pub struct NSOperationQueue;
}
define_objc_type! {
    /// Opaque `NSProcessInfo` instance.
    pub struct NSProcessInfo;
}
define_objc_type! {
    /// Opaque `NSUserDefaults` instance.
    pub struct NSUserDefaults;
}
define_objc_type! {
    /// Opaque `NSBundle` instance.
    pub struct NSBundle;
}
define_objc_type! {
    /// Opaque `NSLocale` instance.
    pub struct NSLocale;
}
define_objc_type! {
    /// Opaque `NSThread` instance.
    pub struct NSThread;
}
define_objc_type! {
    /// Opaque `NSCoder` instance.
    pub struct NSCoder;
}
define_objc_type! {
    /// Opaque `NSKeyedArchiver` instance (subclass of [`NSCoder`]).
    pub struct NSKeyedArchiver;
}
define_objc_type! {
    /// Opaque `NSKeyedUnarchiver` instance (subclass of [`NSCoder`]).
    pub struct NSKeyedUnarchiver;
}
define_objc_type! {
    /// Opaque `NSJSONSerialization` class namespace.
    pub struct NSJSONSerialization;
}
define_objc_type! {
    /// Opaque `NSItemProvider` instance.
    pub struct NSItemProvider;
}
define_objc_type! {
    /// Opaque `NSProgress` instance.
    pub struct NSProgress;
}
define_objc_type! {
    /// Opaque `NSUserActivity` instance.
    pub struct NSUserActivity;
}

impl_objc_deref!(NSNull => NSObject);
impl_objc_deref!(NSValue => NSObject);
impl_objc_deref!(NSNumber => NSValue);
impl_objc_deref!(NSData => NSObject);
impl_objc_deref!(NSDate => NSObject);
impl_objc_deref!(NSError => NSObject);
impl_objc_deref!(NSArray => NSObject);
impl_objc_deref!(NSMutableArray => NSArray);
impl_objc_deref!(NSDictionary => NSObject);
impl_objc_deref!(NSMutableDictionary => NSDictionary);
impl_objc_deref!(NSSet => NSObject);
impl_objc_deref!(NSMutableSet => NSSet);
impl_objc_deref!(NSAttributedString => NSObject);
impl_objc_deref!(NSMutableAttributedString => NSAttributedString);
impl_objc_deref!(NSURL => NSObject);
impl_objc_deref!(NSURLComponents => NSObject);
impl_objc_deref!(NSURLRequest => NSObject);
impl_objc_deref!(NSMutableURLRequest => NSURLRequest);
impl_objc_deref!(NSURLResponse => NSObject);
impl_objc_deref!(NSHTTPURLResponse => NSURLResponse);
impl_objc_deref!(NSURLConnection => NSObject);
impl_objc_deref!(NSNotification => NSObject);
impl_objc_deref!(NSNotificationCenter => NSObject);
impl_objc_deref!(NSOperationQueue => NSObject);
impl_objc_deref!(NSProcessInfo => NSObject);
impl_objc_deref!(NSUserDefaults => NSObject);
impl_objc_deref!(NSBundle => NSObject);
impl_objc_deref!(NSLocale => NSObject);
impl_objc_deref!(NSThread => NSObject);
impl_objc_deref!(NSCoder => NSObject);
impl_objc_deref!(NSKeyedArchiver => NSCoder);
impl_objc_deref!(NSKeyedUnarchiver => NSCoder);
impl_objc_deref!(NSJSONSerialization => NSObject);
impl_objc_deref!(NSItemProvider => NSObject);
impl_objc_deref!(NSProgress => NSObject);
impl_objc_deref!(NSUserActivity => NSObject);

impl_objc_new!(NSObject);
impl_objc_new!(NSArray);
impl_objc_new!(NSMutableArray);
impl_objc_new!(NSDictionary);
impl_objc_new!(NSMutableDictionary);
impl_objc_new!(NSSet);
impl_objc_new!(NSMutableSet);
impl_objc_new!(NSMutableAttributedString);
impl_objc_new!(NSNotificationCenter);
impl_objc_new!(NSOperationQueue);
impl_objc_new!(NSItemProvider);

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    pub static NSKeyValueChangeKindKey: *const AnyObject;
    pub static NSKeyValueChangeNewKey: *const AnyObject;
    pub static NSKeyValueChangeOldKey: *const AnyObject;
    pub static NSKeyValueChangeIndexesKey: *const AnyObject;
    pub static NSKeyValueChangeNotificationIsPriorKey: *const AnyObject;

    pub static NSCocoaErrorDomain: *const AnyObject;
    pub static NSPOSIXErrorDomain: *const AnyObject;
    pub static NSOSStatusErrorDomain: *const AnyObject;
    pub static NSMachErrorDomain: *const AnyObject;
    pub static NSUnderlyingErrorKey: *const AnyObject;
    pub static NSLocalizedDescriptionKey: *const AnyObject;
    pub static NSLocalizedFailureReasonErrorKey: *const AnyObject;
    pub static NSLocalizedRecoverySuggestionErrorKey: *const AnyObject;

    pub static NSCurrentLocaleDidChangeNotification: *const AnyObject;
    pub static NSSystemClockDidChangeNotification: *const AnyObject;
}
