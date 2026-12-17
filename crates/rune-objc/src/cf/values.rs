//! Helpers for `CFArray`, `CFDictionary`, `CFNumber`, `CFData`, `CFBoolean`,
//! and `CFRunLoop`.

use core::ffi::c_void;
use core::ptr;
use std::vec;
use std::vec::Vec;

use super::CfRef;
use super::sys::{
    CF_NUMBER_CGFLOAT, CF_NUMBER_FLOAT32, CF_NUMBER_FLOAT64, CF_NUMBER_SINT32, CF_NUMBER_SINT64,
    CFAllocator, CFArray, CFArrayCreate, CFArrayGetCount, CFArrayGetValueAtIndex, CFBoolean,
    CFBooleanGetValue, CFData, CFDataCreate, CFDataCreateWithBytesNoCopy, CFDataGetBytePtr,
    CFDataGetBytes, CFDataGetLength, CFDictionary, CFDictionaryContainsKey, CFDictionaryCreate,
    CFDictionaryGetCount, CFDictionaryGetValue, CFIndex, CFNumber, CFNumberCreate, CFNumberGetType,
    CFNumberGetValue, CFNumberType, CFRange, CFRunLoop, CFRunLoopGetCurrent, CFRunLoopGetMain,
    CFRunLoopMode, CFRunLoopRunInMode, CFRunLoopRunResult, CFRunLoopStop, CFRunLoopWakeUp,
    CFTimeInterval, kCFAllocatorDefault, kCFBooleanFalse, kCFBooleanTrue, kCFRunLoopDefaultMode,
    kCFTypeArrayCallBacks, kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks,
};

impl CFArray {
    /// Creates an immutable `CFArray` containing CoreFoundation object pointers
    /// using `kCFTypeArrayCallBacks`.
    ///
    /// # Safety
    ///
    /// Every element in `values` must be a valid CoreFoundation (or bridged
    /// Objective-C) object pointer compatible with `CFRetain`/`CFRelease`.
    pub unsafe fn from_ptrs(values: &[*const c_void]) -> CfRef<Self> {
        let count = CFIndex::try_from(values.len()).expect("array length exceeds CFIndex::MAX");
        let data = if values.is_empty() {
            ptr::null()
        } else {
            values.as_ptr()
        };
        // SAFETY: `data` is valid for `count` CF pointers (or null when empty);
        // `kCFTypeArrayCallBacks` is exported by `CoreFoundation`.
        let raw = unsafe {
            CFArrayCreate(
                kCFAllocatorDefault,
                data,
                count,
                &raw const kCFTypeArrayCallBacks,
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("CFArrayCreate returned NULL")
    }

    /// Returns the number of elements in the array.
    #[inline]
    pub fn len(&self) -> usize {
        // SAFETY: `self` is a valid `CFArray`.
        let count = unsafe { CFArrayGetCount(ptr::from_ref(self)) };
        usize::try_from(count).unwrap_or(0)
    }

    /// Returns `true` if the array contains no elements.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the raw element pointer at `index`, or `None` if out of bounds.
    #[inline]
    pub fn get_raw(&self, index: usize) -> Option<*const c_void> {
        if index >= self.len() {
            return None;
        }
        let idx = CFIndex::try_from(index).ok()?;
        // SAFETY: `self` is valid and `0 <= idx < self.len()`.
        Some(unsafe { CFArrayGetValueAtIndex(ptr::from_ref(self), idx) })
    }
}

impl CFDictionary {
    /// Creates an immutable `CFDictionary` from parallel `keys` and `values`
    /// slices using `kCFTypeDictionaryKeyCallBacks` and
    /// `kCFTypeDictionaryValueCallBacks`.
    ///
    /// # Panics
    ///
    /// Panics if `keys.len() != values.len()`.
    ///
    /// # Safety
    ///
    /// Every key and value pointer must be a valid CoreFoundation (or bridged
    /// Objective-C) object pointer compatible with `CFRetain`/`CFRelease`.
    pub unsafe fn from_pairs(keys: &[*const c_void], values: &[*const c_void]) -> CfRef<Self> {
        assert_eq!(
            keys.len(),
            values.len(),
            "CFDictionary keys and values must have equal length"
        );
        let count = CFIndex::try_from(keys.len()).expect("dictionary length exceeds CFIndex::MAX");
        let (k_ptr, v_ptr) = if keys.is_empty() {
            (ptr::null(), ptr::null())
        } else {
            (keys.as_ptr(), values.as_ptr())
        };
        // SAFETY: `k_ptr` and `v_ptr` are valid for `count` CF object pointers
        // (or null when empty); callback tables are exported by `CoreFoundation`.
        let raw = unsafe {
            CFDictionaryCreate(
                kCFAllocatorDefault,
                k_ptr,
                v_ptr,
                count,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("CFDictionaryCreate returned NULL")
    }

    /// Returns the number of entries in the dictionary.
    #[inline]
    pub fn len(&self) -> usize {
        // SAFETY: `self` is a valid `CFDictionary`.
        let count = unsafe { CFDictionaryGetCount(ptr::from_ref(self)) };
        usize::try_from(count).unwrap_or(0)
    }

    /// Returns `true` if the dictionary is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` if `key` is present in the dictionary.
    ///
    /// # Safety
    ///
    /// `key` must be compatible with this dictionary's key callbacks.
    #[inline]
    pub unsafe fn contains_key(&self, key: *const c_void) -> bool {
        // SAFETY: `self` is valid; caller guarantees `key` matches callbacks.
        unsafe { CFDictionaryContainsKey(ptr::from_ref(self), key) != 0 }
    }

    /// Looks up the raw value pointer for `key`, returning `None` if absent.
    ///
    /// # Safety
    ///
    /// `key` must be compatible with this dictionary's key callbacks.
    #[inline]
    pub unsafe fn get_raw(&self, key: *const c_void) -> Option<*const c_void> {
        // SAFETY: Forwarded from caller.
        if !unsafe { self.contains_key(key) } {
            return None;
        }
        // SAFETY: `self` is valid and contains `key`.
        Some(unsafe { CFDictionaryGetValue(ptr::from_ref(self), key) })
    }
}

impl CFNumber {
    /// Creates a `CFNumber` from an `i32`.
    pub fn from_i32(value: i32) -> CfRef<Self> {
        // SAFETY: `&raw const value` points to a valid `i32` matching `CF_NUMBER_SINT32`.
        let raw = unsafe {
            CFNumberCreate(
                kCFAllocatorDefault,
                CF_NUMBER_SINT32,
                (&raw const value).cast::<c_void>(),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("CFNumberCreate returned NULL")
    }

    /// Creates a `CFNumber` from an `i64`.
    pub fn from_i64(value: i64) -> CfRef<Self> {
        // SAFETY: `&raw const value` points to a valid `i64` matching `CF_NUMBER_SINT64`.
        let raw = unsafe {
            CFNumberCreate(
                kCFAllocatorDefault,
                CF_NUMBER_SINT64,
                (&raw const value).cast::<c_void>(),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("CFNumberCreate returned NULL")
    }

    /// Creates a `CFNumber` from an `f32`.
    pub fn from_f32(value: f32) -> CfRef<Self> {
        // SAFETY: `&raw const value` points to a valid `f32` matching `CF_NUMBER_FLOAT32`.
        let raw = unsafe {
            CFNumberCreate(
                kCFAllocatorDefault,
                CF_NUMBER_FLOAT32,
                (&raw const value).cast::<c_void>(),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("CFNumberCreate returned NULL")
    }

    /// Creates a `CFNumber` from an `f64`.
    pub fn from_f64(value: f64) -> CfRef<Self> {
        // SAFETY: `&raw const value` points to a valid `f64` matching `CF_NUMBER_FLOAT64`.
        let raw = unsafe {
            CFNumberCreate(
                kCFAllocatorDefault,
                CF_NUMBER_FLOAT64,
                (&raw const value).cast::<c_void>(),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("CFNumberCreate returned NULL")
    }

    /// Creates a `CFNumber` from a [`CGFloat`](crate::CGFloat).
    pub fn from_cgfloat(value: crate::CGFloat) -> CfRef<Self> {
        // SAFETY: `&raw const value` points to a valid `CGFloat` matching `CF_NUMBER_CGFLOAT`.
        let raw = unsafe {
            CFNumberCreate(
                kCFAllocatorDefault,
                CF_NUMBER_CGFLOAT,
                (&raw const value).cast::<c_void>(),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("CFNumberCreate returned NULL")
    }

    /// Returns the stored `CFNumberType`.
    #[inline]
    pub fn number_type(&self) -> CFNumberType {
        // SAFETY: `self` is a valid `CFNumber`.
        unsafe { CFNumberGetType(ptr::from_ref(self)) }
    }

    /// Extracts the value as `i32`, returning `None` if conversion is lossy.
    #[inline]
    pub fn to_i32(&self) -> Option<i32> {
        let mut out: i32 = 0;
        // SAFETY: `self` is valid and `out` matches `CF_NUMBER_SINT32`.
        let ok = unsafe {
            CFNumberGetValue(
                ptr::from_ref(self),
                CF_NUMBER_SINT32,
                (&raw mut out).cast::<c_void>(),
            )
        };
        (ok != 0).then_some(out)
    }

    /// Extracts the value as `i64`, returning `None` if conversion is lossy.
    #[inline]
    pub fn to_i64(&self) -> Option<i64> {
        let mut out: i64 = 0;
        // SAFETY: `self` is valid and `out` matches `CF_NUMBER_SINT64`.
        let ok = unsafe {
            CFNumberGetValue(
                ptr::from_ref(self),
                CF_NUMBER_SINT64,
                (&raw mut out).cast::<c_void>(),
            )
        };
        (ok != 0).then_some(out)
    }

    /// Extracts the value as `f32`, returning `None` if conversion is lossy.
    #[inline]
    pub fn to_f32(&self) -> Option<f32> {
        let mut out: f32 = 0.0;
        // SAFETY: `self` is valid and `out` matches `CF_NUMBER_FLOAT32`.
        let ok = unsafe {
            CFNumberGetValue(
                ptr::from_ref(self),
                CF_NUMBER_FLOAT32,
                (&raw mut out).cast::<c_void>(),
            )
        };
        (ok != 0).then_some(out)
    }

    /// Extracts the value as `f64`, returning `None` if conversion is lossy.
    #[inline]
    pub fn to_f64(&self) -> Option<f64> {
        let mut out: f64 = 0.0;
        // SAFETY: `self` is valid and `out` matches `CF_NUMBER_FLOAT64`.
        let ok = unsafe {
            CFNumberGetValue(
                ptr::from_ref(self),
                CF_NUMBER_FLOAT64,
                (&raw mut out).cast::<c_void>(),
            )
        };
        (ok != 0).then_some(out)
    }

    /// Extracts the value as [`CGFloat`](crate::CGFloat), returning `None` if
    /// conversion is lossy.
    #[inline]
    pub fn to_cgfloat(&self) -> Option<crate::CGFloat> {
        let mut out: crate::CGFloat = 0.0;
        // SAFETY: `self` is valid and `out` matches `CF_NUMBER_CGFLOAT`.
        let ok = unsafe {
            CFNumberGetValue(
                ptr::from_ref(self),
                CF_NUMBER_CGFLOAT,
                (&raw mut out).cast::<c_void>(),
            )
        };
        (ok != 0).then_some(out)
    }
}

impl CFData {
    /// Creates an immutable `CFData` copying `bytes`.
    pub fn from_bytes(bytes: &[u8]) -> CfRef<Self> {
        let len = CFIndex::try_from(bytes.len()).expect("data length exceeds CFIndex::MAX");
        let data = if bytes.is_empty() {
            ptr::null()
        } else {
            bytes.as_ptr()
        };
        // SAFETY: `data` is valid for `len` bytes (or null when empty).
        let raw = unsafe { CFDataCreate(kCFAllocatorDefault, data, len) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("CFDataCreate returned NULL")
    }

    /// Creates an immutable `CFData` referencing `bytes` without copying them
    /// (`CFDataCreateWithBytesNoCopy`).
    ///
    /// # Safety
    ///
    /// `bytes` must remain valid and immutable for `length` bytes until
    /// `bytes_deallocator` (or the default allocator when `None`) releases the
    /// buffer on whatever thread drops the last reference to the returned
    /// `CFData`. Passing `kCFAllocatorNull` disables deallocation and requires
    /// `bytes` to outlive all references to the returned `CFData`.
    pub unsafe fn from_bytes_no_copy(
        allocator: Option<&CFAllocator>,
        bytes: *const u8,
        length: CFIndex,
        bytes_deallocator: Option<&CFAllocator>,
    ) -> Option<CfRef<Self>> {
        let alloc = allocator.map_or(ptr::null(), ptr::from_ref);
        let dealloc = bytes_deallocator.map_or(ptr::null(), ptr::from_ref);
        // SAFETY: Caller guarantees `bytes`, `length`, and allocator lifetimes.
        let raw = unsafe { CFDataCreateWithBytesNoCopy(alloc, bytes, length, dealloc) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns the number of bytes stored in this `CFData`.
    #[inline]
    pub fn len(&self) -> usize {
        // SAFETY: `self` is a valid `CFData`.
        let len = unsafe { CFDataGetLength(ptr::from_ref(self)) };
        usize::try_from(len).unwrap_or(0)
    }

    /// Returns `true` if this `CFData` holds zero bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Borrows the underlying byte buffer without copying.
    ///
    /// # Safety
    ///
    /// The underlying `CFData` buffer must remain immutable—not mutated through
    /// any alias (such as a `CFMutableData` or external no-copy backing
    /// storage)—for the entire lifetime of the returned slice.
    #[inline]
    pub unsafe fn as_bytes(&self) -> &[u8] {
        let len = self.len();
        if len == 0 {
            return &[];
        }
        // SAFETY: `self` is a valid `CFData` of `len > 0` bytes.
        let ptr = unsafe { CFDataGetBytePtr(ptr::from_ref(self)) };
        if ptr.is_null() {
            return &[];
        }
        // SAFETY: `ptr` is non-null, and the caller guarantees the `len` bytes
        // are not mutated through any alias for the returned slice's lifetime.
        unsafe { core::slice::from_raw_parts(ptr, len) }
    }

    /// Copies the bytes stored in this `CFData` into an owned `Vec<u8>`.
    pub fn to_vec(&self) -> Vec<u8> {
        let len = self.len();
        if len == 0 {
            return Vec::new();
        }
        let Ok(cf_len) = CFIndex::try_from(len) else {
            return Vec::new();
        };
        let mut out = vec![0u8; len];
        // SAFETY: `self` is a valid `CFData`, `0..cf_len` is within its
        // reported length, and `out` is valid for `len` writable bytes.
        unsafe {
            CFDataGetBytes(
                ptr::from_ref(self),
                CFRange::new(0, cf_len),
                out.as_mut_ptr(),
            )
        };
        out
    }
}

impl CFBoolean {
    /// Returns a retained handle to `kCFBooleanTrue` or `kCFBooleanFalse`.
    #[inline]
    pub fn from_bool(value: bool) -> CfRef<Self> {
        // SAFETY: `kCFBooleanTrue` and `kCFBooleanFalse` are constant singleton
        // `CFBooleanRef` globals exported by `CoreFoundation`.
        let raw = unsafe {
            if value {
                kCFBooleanTrue
            } else {
                kCFBooleanFalse
            }
        };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }.expect("kCFBoolean global was NULL")
    }

    /// Returns the Rust `bool` value.
    #[inline]
    pub fn value(&self) -> bool {
        // SAFETY: `self` is a valid `CFBoolean`.
        unsafe { CFBooleanGetValue(ptr::from_ref(self)) != 0 }
    }
}

impl CFRunLoop {
    /// Returns a retained reference to the current thread's run loop.
    #[inline]
    pub fn current() -> CfRef<Self> {
        // SAFETY: `CFRunLoopGetCurrent` returns the current thread's run loop
        // under the Get Rule.
        let raw = unsafe { CFRunLoopGetCurrent() };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }.expect("CFRunLoopGetCurrent returned NULL")
    }

    /// Returns a retained reference to the main thread's run loop.
    #[inline]
    pub fn main() -> CfRef<Self> {
        // SAFETY: `CFRunLoopGetMain` returns the main run loop under the Get Rule.
        let raw = unsafe { CFRunLoopGetMain() };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }.expect("CFRunLoopGetMain returned NULL")
    }

    /// Runs the current thread's run loop in `mode` for up to `seconds`.
    ///
    /// # Safety
    ///
    /// `mode` must be a valid, non-null `CFStringRef` (such as
    /// `kCFRunLoopDefaultMode`).
    #[inline]
    pub unsafe fn run_in_mode(
        mode: CFRunLoopMode,
        seconds: CFTimeInterval,
        return_after_source_handled: bool,
    ) -> CFRunLoopRunResult {
        let flag = u8::from(return_after_source_handled);
        // SAFETY: Caller guarantees `mode` is a valid `CFRunLoopMode`.
        unsafe { CFRunLoopRunInMode(mode, seconds, flag) }
    }

    /// Runs the current thread's run loop in `kCFRunLoopDefaultMode`.
    #[inline]
    pub fn run_default_mode(
        seconds: CFTimeInterval,
        return_after_source_handled: bool,
    ) -> CFRunLoopRunResult {
        // SAFETY: `kCFRunLoopDefaultMode` is a valid `CFStringRef` constant.
        let mode = unsafe { kCFRunLoopDefaultMode };
        // SAFETY: `mode` is a valid `CFRunLoopMode`.
        unsafe { Self::run_in_mode(mode, seconds, return_after_source_handled) }
    }

    /// Stops this run loop.
    #[inline]
    pub fn stop(&self) {
        // SAFETY: `self` is a valid `CFRunLoop`.
        unsafe { CFRunLoopStop(ptr::from_ref(self)) };
    }

    /// Wakes this run loop if it is waiting.
    #[inline]
    pub fn wake_up(&self) {
        // SAFETY: `self` is a valid `CFRunLoop`.
        unsafe { CFRunLoopWakeUp(ptr::from_ref(self)) };
    }
}
