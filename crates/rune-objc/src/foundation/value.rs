//! Objective-C wrappers for [`NSValue`] and [`NSNumber`].

use core::ffi::{CStr, c_char, c_void};
use core::mem;
use core::ptr;

use crate::retained::Retained;
use crate::runtime::{
    AnyObject, BOOL, CGFloat, NSInteger, NSPoint, NSRange, NSRect, NSSize, NSUInteger,
    from_objc_bool, objc_bool,
};
use crate::{class, msg_send};

use super::sys::{NSNumber, NSValue};
#[cfg(target_os = "macos")]
use super::types::NSEdgeInsets;

#[cfg(target_pointer_width = "64")]
const NSRANGE_ENCS: &[&str] = &["{_NSRange=QQ}"];
#[cfg(target_pointer_width = "64")]
const NSPOINT_ENCS: &[&str] = &["{CGPoint=dd}", "{_NSPoint=dd}"];
#[cfg(target_pointer_width = "64")]
const NSSIZE_ENCS: &[&str] = &["{CGSize=dd}", "{_NSSize=dd}"];
#[cfg(target_pointer_width = "64")]
const NSRECT_ENCS: &[&str] = &[
    "{CGRect={CGPoint=dd}{CGSize=dd}}",
    "{_NSRect={_NSPoint=dd}{_NSSize=dd}}",
];

#[cfg(target_pointer_width = "32")]
const NSRANGE_ENCS: &[&str] = &["{_NSRange=II}"];
#[cfg(target_pointer_width = "32")]
const NSPOINT_ENCS: &[&str] = &["{CGPoint=ff}", "{_NSPoint=ff}"];
#[cfg(target_pointer_width = "32")]
const NSSIZE_ENCS: &[&str] = &["{CGSize=ff}", "{_NSSize=ff}"];
#[cfg(target_pointer_width = "32")]
const NSRECT_ENCS: &[&str] = &[
    "{CGRect={CGPoint=ff}{CGSize=ff}}",
    "{_NSRect={_NSPoint=ff}{_NSSize=ff}}",
];

impl NSValue {
    /// Creates an `NSValue` copying `bytes` described by `objc_type`.
    ///
    /// # Safety
    ///
    /// `bytes` must point to a valid, initialized value whose layout and size
    /// match the Objective-C type encoding in `objc_type`.
    #[inline]
    pub unsafe fn with_bytes_objc_type(bytes: *const c_void, objc_type: &CStr) -> Retained<Self> {
        let cls = class!(NSValue);
        // SAFETY: `alloc` + `initWithBytes:objCType:` returns a `+1` instance; caller validates args.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithBytes: bytes, objCType: objc_type.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSValue.initWithBytes:objCType: failed")
    }

    /// Creates an `NSValue` wrapping `range`.
    #[inline]
    pub fn with_range(range: NSRange) -> Retained<Self> {
        let cls = class!(NSValue);
        // SAFETY: `+[NSValue valueWithRange:]` returns an autoreleased `NSValue`.
        let raw: *mut Self = unsafe { msg_send![cls, valueWithRange: range] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSValue valueWithRange:] returned NULL")
    }

    /// Creates an `NSValue` wrapping `point` (macOS).
    #[cfg(target_os = "macos")]
    #[inline]
    pub fn with_point(point: NSPoint) -> Retained<Self> {
        let cls = class!(NSValue);
        // SAFETY: `+[NSValue valueWithPoint:]` returns an autoreleased `NSValue`.
        let raw: *mut Self = unsafe { msg_send![cls, valueWithPoint: point] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSValue valueWithPoint:] returned NULL")
    }

    /// Creates an `NSValue` wrapping `size` (macOS).
    #[cfg(target_os = "macos")]
    #[inline]
    pub fn with_size(size: NSSize) -> Retained<Self> {
        let cls = class!(NSValue);
        // SAFETY: `+[NSValue valueWithSize:]` returns an autoreleased `NSValue`.
        let raw: *mut Self = unsafe { msg_send![cls, valueWithSize: size] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSValue valueWithSize:] returned NULL")
    }

    /// Creates an `NSValue` wrapping `rect` (macOS).
    #[cfg(target_os = "macos")]
    #[inline]
    pub fn with_rect(rect: NSRect) -> Retained<Self> {
        let cls = class!(NSValue);
        // SAFETY: `+[NSValue valueWithRect:]` returns an autoreleased `NSValue`.
        let raw: *mut Self = unsafe { msg_send![cls, valueWithRect: rect] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSValue valueWithRect:] returned NULL")
    }

    /// Creates an `NSValue` wrapping `insets` (macOS).
    #[cfg(target_os = "macos")]
    #[inline]
    pub fn with_edge_insets(insets: NSEdgeInsets) -> Retained<Self> {
        let cls = class!(NSValue);
        // SAFETY: `+[NSValue valueWithEdgeInsets:]` returns an autoreleased `NSValue`.
        let raw: *mut Self = unsafe { msg_send![cls, valueWithEdgeInsets: insets] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSValue valueWithEdgeInsets:] returned NULL")
    }

    /// Returns the raw NUL-terminated Objective-C type encoding (`-[NSValue objCType]`).
    #[inline]
    pub fn objc_type(&self) -> *const c_char {
        // SAFETY: `self` is a valid `NSValue`.
        unsafe { msg_send![self.as_objc_ptr(), objCType] }
    }

    /// Returns the Objective-C type encoding as a borrowed UTF-8 string slice, if valid.
    #[inline]
    pub fn encoding(&self) -> Option<&str> {
        let ptr = self.objc_type();
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `objCType` returns a NUL-terminated string valid for the lifetime of `self`.
        unsafe { CStr::from_ptr(ptr) }.to_str().ok()
    }

    /// Copies the stored value into `buffer` of `size` bytes (`-[NSValue getValue:size:]`).
    ///
    /// # Safety
    ///
    /// `buffer` must be valid for writing `size` bytes, and `size` must equal
    /// the stored value's encoded byte size (otherwise Foundation throws
    /// `NSInvalidArgumentException`).
    #[inline]
    pub unsafe fn get_value_size(&self, buffer: *mut c_void, size: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `buffer` and `size`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), getValue: buffer, size: size];
        }
    }

    fn read_encoded<T: Default>(&self, expected: &[&str]) -> Option<T> {
        let enc = self.encoding()?;
        if !expected.contains(&enc) {
            return None;
        }
        let mut out = T::default();
        // SAFETY: `objCType` matched `T`'s encoding and `out` is `size_of::<T>()` writable bytes.
        unsafe {
            self.get_value_size(
                ptr::from_mut(&mut out).cast::<c_void>(),
                mem::size_of::<T>(),
            );
        }
        Some(out)
    }

    /// Returns the stored [`NSRange`] if `objCType` matches, or `None` otherwise.
    #[inline]
    pub fn get_range(&self) -> Option<NSRange> {
        self.read_encoded(NSRANGE_ENCS)
    }

    /// Returns the stored [`NSPoint`] / `CGPoint` if `objCType` matches, or `None` otherwise.
    #[inline]
    pub fn get_point(&self) -> Option<NSPoint> {
        self.read_encoded(NSPOINT_ENCS)
    }

    /// Returns the stored [`NSSize`] / `CGSize` if `objCType` matches, or `None` otherwise.
    #[inline]
    pub fn get_size(&self) -> Option<NSSize> {
        self.read_encoded(NSSIZE_ENCS)
    }

    /// Returns the stored [`NSRect`] / `CGRect` if `objCType` matches, or `None` otherwise.
    #[inline]
    pub fn get_rect(&self) -> Option<NSRect> {
        self.read_encoded(NSRECT_ENCS)
    }

    /// Returns the stored [`NSRange`] (`-[NSValue rangeValue]`).
    ///
    /// # Safety
    ///
    /// `self` must contain an `NSRange` value; otherwise Foundation throws an exception.
    #[inline]
    pub unsafe fn range_value(&self) -> NSRange {
        // SAFETY: Caller guarantees `self` wraps an `NSRange`.
        unsafe { msg_send![self.as_objc_ptr(), rangeValue] }
    }

    /// Returns `true` if `self` equals `other` (`-[NSValue isEqualToValue:]`).
    #[inline]
    pub fn is_equal_to_value(&self, other: &Self) -> bool {
        // SAFETY: Both `self` and `other` are valid `NSValue` instances.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), isEqualToValue: other.as_objc_ptr()] };
        from_objc_bool(ok)
    }
}

impl NSNumber {
    /// Creates an `NSNumber` wrapping a `bool`.
    #[inline]
    pub fn new_bool(value: bool) -> Retained<Self> {
        let cls = class!(NSNumber);
        // SAFETY: `+[NSNumber numberWithBool:]` returns an autoreleased/tagged `NSNumber`.
        let raw: *mut Self = unsafe { msg_send![cls, numberWithBool: objc_bool(value)] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSNumber numberWithBool:] returned NULL")
    }

    /// Creates an `NSNumber` wrapping an `i32`.
    #[inline]
    pub fn new_i32(value: i32) -> Retained<Self> {
        let cls = class!(NSNumber);
        // SAFETY: `+[NSNumber numberWithInt:]` takes `c_int` (`i32`) and returns an `NSNumber`.
        let raw: *mut Self = unsafe { msg_send![cls, numberWithInt: value] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSNumber numberWithInt:] returned NULL")
    }

    /// Creates an `NSNumber` wrapping a `u32`.
    #[inline]
    pub fn new_u32(value: u32) -> Retained<Self> {
        let cls = class!(NSNumber);
        // SAFETY: `+[NSNumber numberWithUnsignedInt:]` takes `c_uint` (`u32`).
        let raw: *mut Self = unsafe { msg_send![cls, numberWithUnsignedInt: value] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSNumber numberWithUnsignedInt:] returned NULL")
    }

    /// Creates an `NSNumber` wrapping an `i64`.
    #[inline]
    pub fn new_i64(value: i64) -> Retained<Self> {
        let cls = class!(NSNumber);
        // SAFETY: `+[NSNumber numberWithLongLong:]` takes `c_longlong` (`i64`).
        let raw: *mut Self = unsafe { msg_send![cls, numberWithLongLong: value] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSNumber numberWithLongLong:] returned NULL")
    }

    /// Creates an `NSNumber` wrapping a `u64`.
    #[inline]
    pub fn new_u64(value: u64) -> Retained<Self> {
        let cls = class!(NSNumber);
        // SAFETY: `+[NSNumber numberWithUnsignedLongLong:]` takes `c_ulonglong` (`u64`).
        let raw: *mut Self = unsafe { msg_send![cls, numberWithUnsignedLongLong: value] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSNumber numberWithUnsignedLongLong:] returned NULL")
    }

    /// Creates an `NSNumber` wrapping an `NSInteger` (`isize`).
    #[inline]
    pub fn new_isize(value: NSInteger) -> Retained<Self> {
        let cls = class!(NSNumber);
        // SAFETY: `+[NSNumber numberWithInteger:]` takes `NSInteger`.
        let raw: *mut Self = unsafe { msg_send![cls, numberWithInteger: value] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSNumber numberWithInteger:] returned NULL")
    }

    /// Creates an `NSNumber` wrapping an `NSUInteger` (`usize`).
    #[inline]
    pub fn new_usize(value: NSUInteger) -> Retained<Self> {
        let cls = class!(NSNumber);
        // SAFETY: `+[NSNumber numberWithUnsignedInteger:]` takes `NSUInteger`.
        let raw: *mut Self = unsafe { msg_send![cls, numberWithUnsignedInteger: value] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSNumber numberWithUnsignedInteger:] returned NULL")
    }

    /// Creates an `NSNumber` wrapping an `f32`.
    #[inline]
    pub fn new_f32(value: f32) -> Retained<Self> {
        let cls = class!(NSNumber);
        // SAFETY: `+[NSNumber numberWithFloat:]` takes `f32`.
        let raw: *mut Self = unsafe { msg_send![cls, numberWithFloat: value] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSNumber numberWithFloat:] returned NULL")
    }

    /// Creates an `NSNumber` wrapping an `f64`.
    #[inline]
    pub fn new_f64(value: f64) -> Retained<Self> {
        let cls = class!(NSNumber);
        // SAFETY: `+[NSNumber numberWithDouble:]` takes `f64`.
        let raw: *mut Self = unsafe { msg_send![cls, numberWithDouble: value] };
        // SAFETY: Retains the returned instance.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSNumber numberWithDouble:] returned NULL")
    }

    /// Returns the value as `bool`.
    #[inline]
    pub fn bool_value(&self) -> bool {
        // SAFETY: `self` is a valid `NSNumber`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), boolValue] };
        from_objc_bool(v)
    }

    /// Returns the value as `i32`.
    #[inline]
    pub fn int_value(&self) -> i32 {
        // SAFETY: `self` is a valid `NSNumber`.
        unsafe { msg_send![self.as_objc_ptr(), intValue] }
    }

    /// Returns the value as `u32`.
    #[inline]
    pub fn unsigned_int_value(&self) -> u32 {
        // SAFETY: `self` is a valid `NSNumber`.
        unsafe { msg_send![self.as_objc_ptr(), unsignedIntValue] }
    }

    /// Returns the value as `i64`.
    #[inline]
    pub fn long_long_value(&self) -> i64 {
        // SAFETY: `self` is a valid `NSNumber`.
        unsafe { msg_send![self.as_objc_ptr(), longLongValue] }
    }

    /// Returns the value as `u64`.
    #[inline]
    pub fn unsigned_long_long_value(&self) -> u64 {
        // SAFETY: `self` is a valid `NSNumber`.
        unsafe { msg_send![self.as_objc_ptr(), unsignedLongLongValue] }
    }

    /// Returns the value as `NSInteger` (`isize`).
    #[inline]
    pub fn integer_value(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSNumber`.
        unsafe { msg_send![self.as_objc_ptr(), integerValue] }
    }

    /// Returns the value as `NSUInteger` (`usize`).
    #[inline]
    pub fn unsigned_integer_value(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `NSNumber`.
        unsafe { msg_send![self.as_objc_ptr(), unsignedIntegerValue] }
    }

    /// Returns the value as `f32`.
    #[inline]
    pub fn float_value(&self) -> f32 {
        // SAFETY: `self` is a valid `NSNumber`.
        unsafe { msg_send![self.as_objc_ptr(), floatValue] }
    }

    /// Returns the value as `f64`.
    #[inline]
    pub fn double_value(&self) -> f64 {
        // SAFETY: `self` is a valid `NSNumber`.
        unsafe { msg_send![self.as_objc_ptr(), doubleValue] }
    }

    /// Returns the value as [`CGFloat`].
    #[inline]
    pub fn cgfloat_value(&self) -> CGFloat {
        #[cfg(target_pointer_width = "64")]
        {
            self.double_value()
        }
        #[cfg(target_pointer_width = "32")]
        {
            self.float_value()
        }
    }
}
