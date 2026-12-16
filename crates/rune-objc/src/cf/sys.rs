//! Raw `CoreFoundation` framework types, constants, and foreign declarations.

use core::ffi::{c_char, c_void};

use crate::runtime::{Opaque, RefType};

/// CoreFoundation runtime type identifier (`CFTypeID`).
pub type CFTypeID = usize;
/// CoreFoundation hash code (`CFHashCode`).
pub type CFHashCode = usize;
/// CoreFoundation signed index and count (`CFIndex`).
pub type CFIndex = isize;
/// CoreFoundation boolean scalar (`MacTypes.h` `Boolean`, `unsigned char`).
pub type Boolean = u8;
/// CoreFoundation string encoding tag (`CFStringEncoding`).
pub type CFStringEncoding = u32;
/// CoreFoundation time interval in seconds (`CFTimeInterval`).
pub type CFTimeInterval = f64;
/// CoreFoundation numeric format tag (`CFNumberType`).
pub type CFNumberType = CFIndex;
/// Return code from `CFRunLoopRunInMode` (`CFRunLoopRunResult`).
pub type CFRunLoopRunResult = i32;

/// `kCFStringEncodingUTF8`.
pub const CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;

/// `kCFNumberSInt8Type`.
pub const CF_NUMBER_SINT8: CFNumberType = 1;
/// `kCFNumberSInt16Type`.
pub const CF_NUMBER_SINT16: CFNumberType = 2;
/// `kCFNumberSInt32Type`.
pub const CF_NUMBER_SINT32: CFNumberType = 3;
/// `kCFNumberSInt64Type`.
pub const CF_NUMBER_SINT64: CFNumberType = 4;
/// `kCFNumberFloat32Type`.
pub const CF_NUMBER_FLOAT32: CFNumberType = 5;
/// `kCFNumberFloat64Type`.
pub const CF_NUMBER_FLOAT64: CFNumberType = 6;
/// `kCFNumberCFIndexType`.
pub const CF_NUMBER_CFINDEX: CFNumberType = 14;
/// `kCFNumberCGFloatType`.
pub const CF_NUMBER_CGFLOAT: CFNumberType = 16;

/// `kCFRunLoopRunFinished`.
pub const CF_RUN_LOOP_RUN_FINISHED: CFRunLoopRunResult = 1;
/// `kCFRunLoopRunStopped`.
pub const CF_RUN_LOOP_RUN_STOPPED: CFRunLoopRunResult = 2;
/// `kCFRunLoopRunTimedOut`.
pub const CF_RUN_LOOP_RUN_TIMED_OUT: CFRunLoopRunResult = 3;
/// `kCFRunLoopRunHandledSource`.
pub const CF_RUN_LOOP_RUN_HANDLED_SOURCE: CFRunLoopRunResult = 4;

/// CoreFoundation contiguous range (`CFRange`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CFRange {
    pub location: CFIndex,
    pub length: CFIndex,
}

impl CFRange {
    /// Creates a new range.
    #[inline]
    pub const fn new(location: CFIndex, length: CFIndex) -> Self {
        Self { location, length }
    }
}

macro_rules! opaque_cf_struct {
    ($(#[$meta:meta])* $vis:vis struct $name:ident;) => {
        $(#[$meta])*
        #[repr(C)]
        $vis struct $name {
            _priv: [u8; 0],
            _opaque: Opaque,
        }
    };
}

macro_rules! opaque_cf_type {
    ($(#[$meta:meta])* $vis:vis struct $name:ident;) => {
        opaque_cf_struct! {
            $(#[$meta])*
            $vis struct $name;
        }

        // SAFETY: `$name` is a `#[repr(C)]` align-1 zero-sized opaque CF
        // object wrapper; any non-null instance pointer is valid to borrow as `&Self`.
        unsafe impl RefType for $name {}
    };
}

opaque_cf_type! {
    /// Opaque `CFAllocator`.
    pub struct CFAllocator;
}
opaque_cf_type! {
    /// Opaque polymorphic `CFType`.
    pub struct CFType;
}
opaque_cf_type! {
    /// Opaque `CFString`.
    pub struct CFString;
}
opaque_cf_type! {
    /// Opaque `CFArray`.
    pub struct CFArray;
}
opaque_cf_type! {
    /// Opaque `CFDictionary`.
    pub struct CFDictionary;
}
opaque_cf_type! {
    /// Opaque `CFNumber`.
    pub struct CFNumber;
}
opaque_cf_type! {
    /// Opaque `CFData`.
    pub struct CFData;
}
opaque_cf_type! {
    /// Opaque `CFBoolean`.
    pub struct CFBoolean;
}
opaque_cf_type! {
    /// Opaque `CFRunLoop`.
    pub struct CFRunLoop;
}
opaque_cf_struct! {
    /// Opaque callback table for `CFArrayCreate` (passed via `&raw const kCFTypeArrayCallBacks`).
    pub struct CFArrayCallBacks;
}
opaque_cf_struct! {
    /// Opaque key callback table for `CFDictionaryCreate`.
    pub struct CFDictionaryKeyCallBacks;
}
opaque_cf_struct! {
    /// Opaque value callback table for `CFDictionaryCreate`.
    pub struct CFDictionaryValueCallBacks;
}

pub type CFAllocatorRef = *const CFAllocator;
pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const CFString;
pub type CFArrayRef = *const CFArray;
pub type CFDictionaryRef = *const CFDictionary;
pub type CFNumberRef = *const CFNumber;
pub type CFDataRef = *const CFData;
pub type CFBooleanRef = *const CFBoolean;
pub type CFRunLoopRef = *const CFRunLoop;
pub type CFRunLoopMode = CFStringRef;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub static kCFAllocatorDefault: CFAllocatorRef;
    pub static kCFAllocatorNull: CFAllocatorRef;
    pub static kCFBooleanTrue: CFBooleanRef;
    pub static kCFBooleanFalse: CFBooleanRef;
    pub static kCFTypeArrayCallBacks: CFArrayCallBacks;
    pub static kCFTypeDictionaryKeyCallBacks: CFDictionaryKeyCallBacks;
    pub static kCFTypeDictionaryValueCallBacks: CFDictionaryValueCallBacks;
    pub static kCFRunLoopDefaultMode: CFStringRef;
    pub static kCFRunLoopCommonModes: CFStringRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C-unwind" {
    pub fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFEqual(cf1: CFTypeRef, cf2: CFTypeRef) -> Boolean;
    pub fn CFHash(cf: CFTypeRef) -> CFHashCode;
    pub fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;

    pub fn CFStringGetTypeID() -> CFTypeID;
    pub fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: CFStringEncoding,
        is_external_representation: Boolean,
    ) -> CFStringRef;
    pub fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
    pub fn CFStringGetCStringPtr(
        the_string: CFStringRef,
        encoding: CFStringEncoding,
    ) -> *const c_char;
    pub fn CFStringGetBytes(
        the_string: CFStringRef,
        range: CFRange,
        encoding: CFStringEncoding,
        loss_byte: u8,
        is_external_representation: Boolean,
        buffer: *mut u8,
        max_buf_len: CFIndex,
        used_buf_len: *mut CFIndex,
    ) -> CFIndex;

    pub fn CFArrayGetTypeID() -> CFTypeID;
    pub fn CFArrayCreate(
        allocator: CFAllocatorRef,
        values: *const *const c_void,
        num_values: CFIndex,
        call_backs: *const CFArrayCallBacks,
    ) -> CFArrayRef;
    pub fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
    pub fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> *const c_void;

    pub fn CFDictionaryGetTypeID() -> CFTypeID;
    pub fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: CFIndex,
        key_call_backs: *const CFDictionaryKeyCallBacks,
        value_call_backs: *const CFDictionaryValueCallBacks,
    ) -> CFDictionaryRef;
    pub fn CFDictionaryGetCount(the_dict: CFDictionaryRef) -> CFIndex;
    pub fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    pub fn CFDictionaryContainsKey(the_dict: CFDictionaryRef, key: *const c_void) -> Boolean;

    pub fn CFNumberGetTypeID() -> CFTypeID;
    pub fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: CFNumberType,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    pub fn CFNumberGetType(number: CFNumberRef) -> CFNumberType;
    pub fn CFNumberGetValue(
        number: CFNumberRef,
        the_type: CFNumberType,
        value_ptr: *mut c_void,
    ) -> Boolean;

    pub fn CFBooleanGetTypeID() -> CFTypeID;
    pub fn CFBooleanGetValue(boolean: CFBooleanRef) -> Boolean;

    pub fn CFDataGetTypeID() -> CFTypeID;
    pub fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
    pub fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
    pub fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
    pub fn CFDataGetBytes(the_data: CFDataRef, range: CFRange, buffer: *mut u8);

    pub fn CFRunLoopGetTypeID() -> CFTypeID;
    pub fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    pub fn CFRunLoopGetMain() -> CFRunLoopRef;
    pub fn CFRunLoopRun();
    pub fn CFRunLoopRunInMode(
        mode: CFRunLoopMode,
        seconds: CFTimeInterval,
        return_after_source_handled: Boolean,
    ) -> CFRunLoopRunResult;
    pub fn CFRunLoopStop(rl: CFRunLoopRef);
    pub fn CFRunLoopWakeUp(rl: CFRunLoopRef);
}
