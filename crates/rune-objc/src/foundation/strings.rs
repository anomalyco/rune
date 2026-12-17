//! Objective-C helpers on [`NSString`], [`NSData`], [`NSAttributedString`],
//! and [`NSMutableAttributedString`].

use core::ffi::{c_char, c_void};
use core::ptr;
use std::vec;
use std::vec::Vec;

use crate::cf::NSString;
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSRange, NSUInteger, from_objc_bool};
use crate::{class, msg_send};

use super::sys::{NSAttributedString, NSData, NSDictionary, NSMutableAttributedString, NSObject};

impl NSString {
    /// Returns the length of this string in UTF-16 code units.
    #[inline]
    pub fn length(&self) -> NSUInteger {
        self.as_cf().utf16_len()
    }

    /// Returns `true` if this string contains zero UTF-16 code units.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.length() == 0
    }

    /// Compares this string for equality with `other` (`-[NSString isEqualToString:]`).
    #[inline]
    pub fn is_equal_to_string(&self, other: &Self) -> bool {
        // SAFETY: Both `self` and `other` are valid toll-free bridged `NSString`s.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), isEqualToString: other.as_objc_ptr()] };
        from_objc_bool(ok)
    }

    /// Returns a new string formed by appending `other` (`-[NSString stringByAppendingString:]`).
    #[inline]
    pub fn string_by_appending(&self, other: &Self) -> Self {
        // SAFETY: Both `self` and `other` are valid `NSString`s.
        let raw: *const AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), stringByAppendingString: other.as_objc_ptr()] };
        // SAFETY: Retains the returned autoreleased `NSString *`.
        unsafe { Self::retain_ptr(raw) }.expect("NSString.stringByAppendingString: returned NULL")
    }

    /// Returns the prefix up to UTF-16 code-unit offset `index`, or `None` if
    /// `index > self.length()`.
    #[inline]
    pub fn substring_to_index(&self, index: NSUInteger) -> Option<Self> {
        if index > self.length() {
            return None;
        }
        // SAFETY: `self` is valid and `index <= self.length()`.
        let raw: *const AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), substringToIndex: index] };
        // SAFETY: Retains the returned autoreleased `NSString *`.
        unsafe { Self::retain_ptr(raw) }
    }

    /// Returns a NUL-terminated UTF-8 pointer managed by Foundation's interior
    /// buffer/autorelease pool (`-[NSString UTF8String]`).
    #[inline]
    pub fn utf8_string(&self) -> *const c_char {
        // SAFETY: `self` is a valid `NSString`.
        unsafe { msg_send![self.as_objc_ptr(), UTF8String] }
    }
}

impl NSData {
    /// Creates an immutable `NSData` copying `bytes` via `initWithBytes:length:`.
    #[inline]
    pub fn with_bytes(bytes: &[u8]) -> Retained<Self> {
        let cls = class!(NSData);
        let ptr = if bytes.is_empty() {
            ptr::null()
        } else {
            bytes.as_ptr().cast::<c_void>()
        };
        let len: NSUInteger = bytes.len();
        // SAFETY: `alloc` + `initWithBytes:length:` copies `len` bytes from `ptr` and returns `+1`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithBytes: ptr, length: len]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSData.initWithBytes:length: failed")
    }

    /// Returns the number of bytes stored in this `NSData`.
    #[inline]
    pub fn len(&self) -> usize {
        // SAFETY: `self` is a valid `NSData`.
        unsafe { msg_send![self.as_objc_ptr(), length] }
    }

    /// Returns `true` if this `NSData` holds zero bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Borrows the underlying byte buffer without copying (`-[NSData bytes]`).
    ///
    /// # Safety
    ///
    /// The underlying buffer must remain immutable—not mutated through any alias
    /// (such as an `NSMutableData` subclass or no-copy backing store)—for the
    /// entire lifetime of the returned slice.
    #[inline]
    pub unsafe fn as_bytes(&self) -> &[u8] {
        let len = self.len();
        if len == 0 {
            return &[];
        }
        // SAFETY: `self` is a valid `NSData` of `len > 0` bytes.
        let ptr: *const c_void = unsafe { msg_send![self.as_objc_ptr(), bytes] };
        if ptr.is_null() {
            return &[];
        }
        // SAFETY: `ptr` is non-null; caller guarantees no concurrent mutation.
        unsafe { core::slice::from_raw_parts(ptr.cast::<u8>(), len) }
    }

    /// Copies the bytes stored in this `NSData` into an owned `Vec<u8>`.
    pub fn to_vec(&self) -> Vec<u8> {
        let len = self.len();
        if len == 0 {
            return Vec::new();
        }
        let mut out = vec![0u8; len];
        // SAFETY: `self` is valid and `out` is writable for `len` bytes.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                getBytes: out.as_mut_ptr().cast::<c_void>(),
                length: len
            ];
        }
        out
    }
}

impl NSAttributedString {
    /// Creates an `NSAttributedString` with plain text `string` and no attributes.
    #[inline]
    pub fn from_nsstring(string: &NSString) -> Retained<Self> {
        let cls = class!(NSAttributedString);
        // SAFETY: `alloc` + `initWithString:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithString: string.as_objc_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSAttributedString.initWithString: failed")
    }

    /// Creates an `NSAttributedString` with `string` and optional `attributes`.
    ///
    /// # Safety
    ///
    /// If `attributes` is `Some`, its keys must be valid `NSString` attribute
    /// names and its values must match the attribute types expected by Foundation/UIKit/AppKit.
    #[inline]
    pub unsafe fn with_string_attributes(
        string: &NSString,
        attributes: Option<&NSDictionary>,
    ) -> Retained<Self> {
        let cls = class!(NSAttributedString);
        // SAFETY: `alloc` + `initWithString:attributes:` returns `+1`; caller validates `attributes`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithString: string.as_objc_ptr(),
                attributes: opt_ptr(attributes)
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSAttributedString.initWithString:attributes: failed")
    }

    /// Creates a copy of `other` (`initWithAttributedString:`).
    #[inline]
    pub fn from_attributed_string(other: &Self) -> Retained<Self> {
        let cls = class!(NSAttributedString);
        // SAFETY: `alloc` + `initWithAttributedString:` returns `+1`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithAttributedString: other.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSAttributedString.initWithAttributedString: failed")
    }

    /// Returns the retained backing character string (`-[NSAttributedString string]`).
    #[inline]
    pub fn string(&self) -> NSString {
        // SAFETY: `self` is a valid `NSAttributedString`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), string] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSAttributedString.string returned NULL")
    }

    /// Returns the length in UTF-16 code units.
    #[inline]
    pub fn length(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `NSAttributedString`.
        unsafe { msg_send![self.as_objc_ptr(), length] }
    }

    /// Returns `true` if the attributed string is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.length() == 0
    }

    /// Returns the retained value of attribute `name` at UTF-16 `index`, or
    /// `None` if absent or if `index >= self.length()`.
    #[inline]
    pub fn attribute_at_index(
        &self,
        name: &NSString,
        index: NSUInteger,
        effective_range: Option<&mut NSRange>,
    ) -> Option<Retained<AnyObject>> {
        if index >= self.length() {
            return None;
        }
        let range_ptr = effective_range.map_or(ptr::null_mut(), ptr::from_mut);
        // SAFETY: `self` and `name` are valid, `index < self.length()`, and `range_ptr` is null or writable.
        let raw: *mut AnyObject = unsafe {
            msg_send![
                self.as_objc_ptr(),
                attribute: name.as_objc_ptr(),
                atIndex: index,
                effectiveRange: range_ptr
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl NSMutableAttributedString {
    /// Creates an `NSMutableAttributedString` initialized with plain `string`.
    #[inline]
    pub fn from_nsstring(string: &NSString) -> Retained<Self> {
        let cls = class!(NSMutableAttributedString);
        // SAFETY: `alloc` + `initWithString:` returns a `+1` mutable instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithString: string.as_objc_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSMutableAttributedString.initWithString: failed")
    }

    /// Creates an `NSMutableAttributedString` copied from `other`.
    #[inline]
    pub fn from_attributed_string(other: &NSAttributedString) -> Retained<Self> {
        let cls = class!(NSMutableAttributedString);
        // SAFETY: `alloc` + `initWithAttributedString:` returns a `+1` mutable instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithAttributedString: other.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSMutableAttributedString.initWithAttributedString: failed")
    }

    /// Replaces the entire contents with `other` (`-[NSMutableAttributedString setAttributedString:]`).
    #[inline]
    pub fn set_attributed_string(&self, other: &NSAttributedString) {
        // SAFETY: Both `self` and `other` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAttributedString: other.as_ptr()];
        }
    }
}

/// Raw bitmask alias for [`NSTextCheckingType`] (`NSTextCheckingTypes`).
pub type NSTextCheckingTypes = u64;

define_bitflags! {
    /// Kinds of data detected by Foundation's `NSDataDetector` and AppKit's
    /// `NSSpellChecker` (`NSTextCheckingType`).
    pub struct NSTextCheckingType(u64) {
        const Orthography = 1 << 0;
        const Spelling = 1 << 1;
        const Grammar = 1 << 2;
        const Date = 1 << 3;
        const Address = 1 << 4;
        const Link = 1 << 5;
        const Quote = 1 << 6;
        const Dash = 1 << 7;
        const Replacement = 1 << 8;
        const Correction = 1 << 9;
        const RegularExpression = 1 << 10;
        const PhoneNumber = 1 << 11;
        const TransitInformation = 1 << 12;
    }
}

define_objc_type! {
    /// Opaque `NSTextCheckingResult` instance describing a single detected
    /// match (such as a misspelled word or grammar issue).
    pub struct NSTextCheckingResult;
}

define_objc_type! {
    /// Opaque `NSOrthography` instance describing the linguistic script and
    /// language content of a text segment.
    pub struct NSOrthography;
}

impl_objc_deref!(NSTextCheckingResult => NSObject);
impl_objc_deref!(NSOrthography => NSObject);

impl NSTextCheckingResult {
    /// Returns the kind of match represented by this result (`-[NSTextCheckingResult resultType]`).
    #[inline]
    pub fn result_type(&self) -> NSTextCheckingType {
        // SAFETY: `self` is a valid `NSTextCheckingResult`.
        unsafe { msg_send![self.as_objc_ptr(), resultType] }
    }

    /// Returns the UTF-16 character range of the match (`-[NSTextCheckingResult range]`).
    #[inline]
    pub fn range(&self) -> NSRange {
        // SAFETY: `self` is a valid `NSTextCheckingResult`.
        unsafe { msg_send![self.as_objc_ptr(), range] }
    }
}

impl NSOrthography {
    /// Returns the dominant ISO 15924 script identifier (`-[NSOrthography dominantScript]`).
    #[inline]
    pub fn dominant_script(&self) -> NSString {
        // SAFETY: `self` is a valid `NSOrthography`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), dominantScript] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSOrthography.dominantScript returned NULL")
    }

    /// Returns the dominant BCP 47 language identifier (`-[NSOrthography dominantLanguage]`).
    #[inline]
    pub fn dominant_language(&self) -> NSString {
        // SAFETY: `self` is a valid `NSOrthography`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), dominantLanguage] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSOrthography.dominantLanguage returned NULL")
    }

    /// Returns the map from ISO 15924 script codes to arrays of language
    /// identifiers (`-[NSOrthography languageMap]`).
    #[inline]
    pub fn language_map(&self) -> Retained<NSDictionary> {
        // SAFETY: `self` is a valid `NSOrthography`.
        let raw: *mut NSDictionary = unsafe { msg_send![self.as_objc_ptr(), languageMap] };
        // SAFETY: Retains the returned dictionary.
        unsafe { Retained::retain_raw(raw) }.expect("NSOrthography.languageMap returned NULL")
    }
}
