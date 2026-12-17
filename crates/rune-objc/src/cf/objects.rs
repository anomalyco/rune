//! Helpers for `CFAllocator`, `CFURL`, `CFAttributedString`, `CFSet`, and
//! `CFError`.

use core::ffi::c_void;
use core::ptr;

use super::CfRef;
use super::sys::{
    CFAllocator, CFAllocatorContext, CFAllocatorCreate, CFAttributedString,
    CFAttributedStringCreate, CFAttributedStringGetLength, CFAttributedStringGetString,
    CFAttributedStringGetTypeID, CFDictionary, CFError, CFErrorCopyDescription, CFErrorGetCode,
    CFErrorGetDomain, CFErrorGetTypeID, CFIndex, CFSet, CFSetContainsValue, CFSetCreate,
    CFSetGetCount, CFSetGetTypeID, CFString, CFTypeID, CFURL, CFURLCopyFileSystemPath,
    CFURLCreateFromFileSystemRepresentation, CFURLCreateWithFileSystemPath, CFURLGetString,
    CFURLGetTypeID, CFURLPathStyle, kCFAllocatorDefault, kCFTypeSetCallBacks,
};

impl CFAllocator {
    /// Creates a custom `CFAllocator` from `context` (`CFAllocatorCreate`).
    ///
    /// # Safety
    ///
    /// `context` must point to a valid, initialized [`CFAllocatorContext`]
    /// whose callback pointers uphold CoreFoundation's allocator contract (any
    /// `retain`/`release`/`deallocate` hooks may run on arbitrary threads when
    /// objects backed by the allocator are dropped, so captured state in `info`
    /// must be appropriately `'static` and thread-safe).
    #[inline]
    pub unsafe fn create(
        allocator: Option<&Self>,
        context: &mut CFAllocatorContext,
    ) -> Option<CfRef<Self>> {
        let alloc = allocator.map_or(ptr::null(), ptr::from_ref);
        // SAFETY: Caller guarantees `context` and its callbacks are valid.
        let raw = unsafe { CFAllocatorCreate(alloc, ptr::from_mut(context)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }
}

impl CFURL {
    /// Returns the CoreFoundation runtime type ID for `CFURL`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CFURLGetTypeID() }
    }

    /// Creates a file URL from a `CFString` path (`CFURLCreateWithFileSystemPath`).
    #[inline]
    pub fn with_file_system_path(
        file_path: &CFString,
        path_style: CFURLPathStyle,
        is_directory: bool,
    ) -> Option<CfRef<Self>> {
        // SAFETY: `file_path` is a valid `CFString`; `kCFAllocatorDefault` is valid.
        let raw = unsafe {
            CFURLCreateWithFileSystemPath(
                kCFAllocatorDefault,
                ptr::from_ref(file_path),
                path_style,
                u8::from(is_directory),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a file URL from raw POSIX path bytes
    /// (`CFURLCreateFromFileSystemRepresentation`).
    #[inline]
    pub fn from_file_system_representation(
        bytes: &[u8],
        is_directory: bool,
    ) -> Option<CfRef<Self>> {
        if bytes.is_empty() {
            return None;
        }
        let len = CFIndex::try_from(bytes.len()).ok()?;
        // SAFETY: `bytes.as_ptr()` is valid for `len` bytes.
        let raw = unsafe {
            CFURLCreateFromFileSystemRepresentation(
                kCFAllocatorDefault,
                bytes.as_ptr(),
                len,
                u8::from(is_directory),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies the URL's path formatted with `path_style` (`CFURLCopyFileSystemPath`).
    #[inline]
    pub fn copy_file_system_path(&self, path_style: CFURLPathStyle) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is a valid `CFURL`.
        let raw = unsafe { CFURLCopyFileSystemPath(ptr::from_ref(self), path_style) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns a retained string representation of the URL (`CFURLGetString`).
    #[inline]
    pub fn string(&self) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is a valid `CFURL`.
        let raw = unsafe { CFURLGetString(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }
}

impl CFAttributedString {
    /// Returns the CoreFoundation runtime type ID for `CFAttributedString`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CFAttributedStringGetTypeID() }
    }

    /// Creates an immutable attributed string (`CFAttributedStringCreate`).
    ///
    /// # Safety
    ///
    /// If `attributes` is `Some`, its keys must be `CFString` instances and its
    /// values must be valid CoreFoundation/CoreText attribute objects.
    #[inline]
    pub unsafe fn create(
        string: &CFString,
        attributes: Option<&CFDictionary>,
    ) -> Option<CfRef<Self>> {
        let attrs = attributes.map_or(ptr::null(), ptr::from_ref);
        // SAFETY: `string` is valid; caller guarantees `attributes` entries are valid.
        let raw =
            unsafe { CFAttributedStringCreate(kCFAllocatorDefault, ptr::from_ref(string), attrs) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns a retained copy of the underlying string (`CFAttributedStringGetString`).
    #[inline]
    pub fn string(&self) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is a valid `CFAttributedString`.
        let raw = unsafe { CFAttributedStringGetString(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns the length of the attributed string in UTF-16 code units.
    #[inline]
    pub fn len(&self) -> usize {
        // SAFETY: `self` is a valid `CFAttributedString`.
        let len = unsafe { CFAttributedStringGetLength(ptr::from_ref(self)) };
        usize::try_from(len).unwrap_or(0)
    }

    /// Returns `true` if the attributed string contains zero UTF-16 code units.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl CFSet {
    /// Returns the CoreFoundation runtime type ID for `CFSet`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CFSetGetTypeID() }
    }

    /// Creates an immutable `CFSet` from CoreFoundation object pointers using
    /// `kCFTypeSetCallBacks`.
    ///
    /// # Safety
    ///
    /// Every element in `values` must be a valid CoreFoundation (or bridged
    /// Objective-C) object pointer compatible with `CFRetain`/`CFRelease`.
    pub unsafe fn from_ptrs(values: &[*const c_void]) -> CfRef<Self> {
        let count = CFIndex::try_from(values.len()).expect("set length exceeds CFIndex::MAX");
        let data = if values.is_empty() {
            ptr::null()
        } else {
            values.as_ptr()
        };
        // SAFETY: `data` is valid for `count` CF pointers (or null when empty);
        // `kCFTypeSetCallBacks` is exported by `CoreFoundation`.
        let raw = unsafe {
            CFSetCreate(
                kCFAllocatorDefault,
                data,
                count,
                &raw const kCFTypeSetCallBacks,
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("CFSetCreate returned NULL")
    }

    /// Returns the number of elements in the set.
    #[inline]
    pub fn len(&self) -> usize {
        // SAFETY: `self` is a valid `CFSet`.
        let count = unsafe { CFSetGetCount(ptr::from_ref(self)) };
        usize::try_from(count).unwrap_or(0)
    }

    /// Returns `true` if the set contains no elements.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` if `value` is present in the set.
    ///
    /// # Safety
    ///
    /// `value` must be compatible with this set's callbacks.
    #[inline]
    pub unsafe fn contains(&self, value: *const c_void) -> bool {
        // SAFETY: `self` is valid; caller guarantees `value` matches callbacks.
        unsafe { CFSetContainsValue(ptr::from_ref(self), value) != 0 }
    }
}

impl CFError {
    /// Returns the CoreFoundation runtime type ID for `CFError`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CFErrorGetTypeID() }
    }

    /// Returns the retained error domain string (`CFErrorGetDomain`).
    #[inline]
    pub fn domain(&self) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is a valid `CFError`.
        let raw = unsafe { CFErrorGetDomain(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns the integer error code (`CFErrorGetCode`).
    #[inline]
    pub fn code(&self) -> CFIndex {
        // SAFETY: `self` is a valid `CFError`.
        unsafe { CFErrorGetCode(ptr::from_ref(self)) }
    }

    /// Copies the localized human-readable error description
    /// (`CFErrorCopyDescription`).
    #[inline]
    pub fn copy_description(&self) -> Option<CfRef<CFString>> {
        // SAFETY: `self` is a valid `CFError`.
        let raw = unsafe { CFErrorCopyDescription(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }
}
