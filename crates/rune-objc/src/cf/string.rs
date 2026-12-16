//! UTF-8 [`CFString`] helpers and the toll-free bridged [`NSString`] wrapper.

use core::ffi::c_char;
use core::fmt;
use core::ptr;
use std::string::String;
use std::vec;

use crate::retained::Retained;
use crate::runtime::AnyObject;

use super::CfRef;
use super::sys::{
    CF_STRING_ENCODING_UTF8, CFIndex, CFRange, CFString, CFStringCreateWithBytes, CFStringGetBytes,
    CFStringGetCStringPtr, CFStringGetLength, CFStringRef, kCFAllocatorDefault,
};

/// Decodes a valid, non-null `CFStringRef` (or toll-free bridged `NSString *`)
/// into a UTF-8 `String`, preserving embedded NUL bytes.
///
/// # Safety
///
/// `ptr` must be a valid, non-null `CFStringRef` (or toll-free bridged
/// `NSString *`).
unsafe fn cf_string_to_string(ptr: CFStringRef) -> String {
    // SAFETY: Caller guarantees `ptr` is a valid, non-null `CFStringRef`.
    let utf16_len = unsafe { CFStringGetLength(ptr) };
    if utf16_len <= 0 {
        return String::new();
    }
    let range = CFRange::new(0, utf16_len);
    let mut needed: CFIndex = 0;
    // SAFETY: Passing a null buffer computes the required UTF-8 byte count into
    // `needed` without writing memory.
    let converted = unsafe {
        CFStringGetBytes(
            ptr,
            range,
            CF_STRING_ENCODING_UTF8,
            0,
            0,
            ptr::null_mut(),
            0,
            &raw mut needed,
        )
    };
    let loss_byte = if converted == utf16_len {
        0
    } else {
        needed = 0;
        // SAFETY: Re-queries byte count substituting `'?'` for unpaired UTF-16
        // surrogates when lossless conversion stopped early.
        unsafe {
            CFStringGetBytes(
                ptr,
                range,
                CF_STRING_ENCODING_UTF8,
                b'?',
                0,
                ptr::null_mut(),
                0,
                &raw mut needed,
            );
        }
        b'?'
    };
    let Ok(cap) = usize::try_from(needed) else {
        return String::new();
    };
    if cap == 0 {
        return String::new();
    }
    let mut buf = vec![0u8; cap];
    let mut written: CFIndex = 0;
    // SAFETY: `buf` is valid for `needed` writable bytes and `ptr` is valid.
    unsafe {
        CFStringGetBytes(
            ptr,
            range,
            CF_STRING_ENCODING_UTF8,
            loss_byte,
            0,
            buf.as_mut_ptr(),
            needed,
            &raw mut written,
        );
    }
    let len = usize::try_from(written).unwrap_or(0).min(cap);
    buf.truncate(len);
    String::from_utf8(buf).unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

impl CFString {
    /// Creates an immutable `CFString` by copying UTF-8 bytes from `s`.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> CfRef<Self> {
        let len = CFIndex::try_from(s.len()).expect("string length exceeds CFIndex::MAX");
        // SAFETY: `s.as_ptr()` is valid for `len` UTF-8 bytes;
        // `CFStringCreateWithBytes` follows the Create Rule.
        let raw = unsafe {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                s.as_ptr(),
                len,
                CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("CFStringCreateWithBytes returned NULL")
    }

    /// Returns the number of UTF-16 code units in this string.
    #[inline]
    pub fn utf16_len(&self) -> usize {
        // SAFETY: `self` is a valid `CFString`.
        let len = unsafe { CFStringGetLength(ptr::from_ref(self)) };
        usize::try_from(len).unwrap_or(0)
    }

    /// Returns a fast-path UTF-8 C string pointer if `CFString` can expose one
    /// without allocating, or null otherwise.
    #[inline]
    pub fn c_string_ptr(&self) -> *const c_char {
        // SAFETY: `self` is a valid `CFString`.
        unsafe { CFStringGetCStringPtr(ptr::from_ref(self), CF_STRING_ENCODING_UTF8) }
    }

    /// Copies this string into an owned UTF-8 [`String`].
    #[inline]
    pub fn to_string_utf8(&self) -> String {
        // SAFETY: `self` is a valid, non-null `CFString`.
        unsafe { cf_string_to_string(ptr::from_ref(self)) }
    }

    /// Copies a raw non-null `CFStringRef` into an owned UTF-8 [`String`].
    ///
    /// # Safety
    ///
    /// `ptr` must be a valid, non-null `CFStringRef` (or toll-free bridged
    /// `NSString *`).
    #[inline]
    pub unsafe fn read_ptr(ptr: CFStringRef) -> String {
        // SAFETY: Forwarded from caller.
        unsafe { cf_string_to_string(ptr) }
    }
}

impl fmt::Display for CFString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string_utf8())
    }
}

/// Owned Objective-C `NSString` backed by its toll-free bridged [`CFString`].
///
/// Using CoreFoundation's toll-free bridge lets callers create and read
/// `NSString` instances without linking the `Foundation` framework while still
/// passing [`Self::as_objc_ptr`] directly to Objective-C APIs expecting
/// `NSString *`.
#[repr(transparent)]
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct NSString {
    inner: CfRef<CFString>,
}

impl NSString {
    /// Creates an owned `NSString` containing a copy of UTF-8 slice `s`.
    #[allow(clippy::should_implement_trait)]
    #[inline]
    pub fn from_str(s: &str) -> Self {
        Self {
            inner: CFString::from_str(s),
        }
    }

    /// Wraps an owned [`CfRef<CFString>`] via toll-free bridging.
    #[inline]
    pub const fn from_cf(inner: CfRef<CFString>) -> Self {
        Self { inner }
    }

    /// Adopts an already-retained (`+1`) `NSString *` without retaining it.
    ///
    /// # Safety
    ///
    /// If non-null, `ptr` must be a valid `NSString *` (or `CFStringRef`) with
    /// a `+1` retain count transferred to this `NSString`.
    #[inline]
    pub unsafe fn from_retained_ptr(ptr: *mut AnyObject) -> Option<Self> {
        // SAFETY: `NSString *` is toll-free bridged with `CFStringRef`.
        unsafe { CfRef::from_create_rule(ptr.cast_const().cast::<CFString>()) }
            .map(|inner| Self { inner })
    }

    /// Retains a borrowed `NSString *` via `CFRetain`.
    ///
    /// # Safety
    ///
    /// If non-null, `ptr` must be a valid `NSString *` (or `CFStringRef`).
    #[inline]
    pub unsafe fn retain_ptr(ptr: *const AnyObject) -> Option<Self> {
        // SAFETY: `NSString *` is toll-free bridged with `CFStringRef`.
        unsafe { CfRef::from_get_rule(ptr.cast::<CFString>()) }.map(|inner| Self { inner })
    }

    /// Borrows the underlying [`CfRef<CFString>`].
    #[inline]
    pub const fn as_cf(&self) -> &CfRef<CFString> {
        &self.inner
    }

    /// Returns the raw `CFStringRef`.
    #[inline]
    pub const fn as_ptr(&self) -> CFStringRef {
        self.inner.as_ptr()
    }

    /// Returns the pointer typed as an Objective-C `*const AnyObject` (`NSString *`).
    #[inline]
    pub const fn as_objc_ptr(&self) -> *const AnyObject {
        self.inner.as_ptr().cast::<AnyObject>()
    }

    /// Releases Rust ownership without releasing the string and returns its raw
    /// `NSString *` pointer (`+1` retain count).
    #[must_use]
    #[inline]
    pub fn into_raw(self) -> *mut AnyObject {
        self.inner.into_raw().cast_mut().cast::<AnyObject>()
    }

    /// Converts this `NSString` into a [`Retained<AnyObject>`] via toll-free
    /// bridging (the process must share CF and Objective-C reference counts, as
    /// guaranteed on Apple platforms).
    #[inline]
    pub fn into_retained(self) -> Retained<AnyObject> {
        let raw = self.into_raw();
        // SAFETY: `raw` is non-null and `+1` retained.
        unsafe { Retained::from_retained(raw) }.expect("NSString pointer was unexpectedly NULL")
    }

    /// Copies the string contents into an owned UTF-8 [`String`].
    #[inline]
    pub fn to_string_utf8(&self) -> String {
        self.inner.to_string_utf8()
    }

    /// Copies a raw non-null `NSString *` into an owned UTF-8 [`String`].
    ///
    /// # Safety
    ///
    /// `ptr` must be a valid, non-null `NSString *` (or `CFStringRef`).
    #[inline]
    pub unsafe fn read_ptr(ptr: *const AnyObject) -> String {
        // SAFETY: Forwarded from caller; `NSString *` is toll-free bridged with `CFStringRef`.
        unsafe { cf_string_to_string(ptr.cast::<CFString>()) }
    }
}

impl From<&str> for NSString {
    #[inline]
    fn from(value: &str) -> Self {
        Self::from_str(value)
    }
}

impl fmt::Display for NSString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string_utf8())
    }
}

impl fmt::Debug for NSString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.to_string_utf8(), f)
    }
}
