//! Raw Apple Objective-C runtime ABI types, geometry primitives, foreign
//! function bindings (`libobjc`), and `objc_msgSend` dispatch helpers.

mod dispatch;

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_void};
use core::marker::{PhantomData, PhantomPinned};
#[cfg(target_arch = "x86_64")]
use core::mem;
use core::ptr::{self, NonNull};

pub use dispatch::{__send_msg, __send_msg_super, MsgArgs, ObjcObject, Receiver};

/// Marker making opaque Objective-C / CoreFoundation structs `!Send`, `!Sync`,
/// `!Unpin`, and `!Freeze` (interior-mutable behind shared references).
pub(crate) type Opaque = UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>;

/// Marker trait for concrete, opaque Objective-C and CoreFoundation wrapper
/// types whose pointers are valid and aligned to borrow as `&Self` via
/// `Deref` on [`Retained<T>`](crate::Retained) or [`CfRef<T>`](crate::CfRef).
///
/// Explicitly **not** implemented for erased pointer targets such as
/// `core::ffi::c_void`.
///
/// # Safety
///
/// Any non-null pointer to an Objective-C or CoreFoundation instance of `Self`
/// (including tagged pointers, where applicable) must be valid and aligned to
/// form a shared reference `&Self`—typically because `Self` is a `#[repr(C)]`,
/// align-1 zero-sized opaque wrapper backed by `[u8; 0]` and an
/// `UnsafeCell<PhantomData<...>>` marker.
pub unsafe trait RefType {}

macro_rules! opaque_objc_type {
    ($(#[$meta:meta])* $vis:vis struct $name:ident;) => {
        $(#[$meta])*
        #[repr(C)]
        $vis struct $name {
            _priv: [u8; 0],
            _opaque: Opaque,
        }
    };
}

opaque_objc_type! {
    /// Opaque Objective-C object instance (`struct objc_object`).
    pub struct AnyObject;
}

opaque_objc_type! {
    /// Opaque Objective-C class descriptor (`struct objc_class`).
    pub struct Class;
}

opaque_objc_type! {
    /// Opaque Objective-C protocol descriptor (`Protocol`).
    pub struct Protocol;
}

opaque_objc_type! {
    /// Opaque Objective-C instance variable descriptor (`struct objc_ivar`).
    pub struct Ivar;
}

opaque_objc_type! {
    /// Opaque Objective-C method descriptor (`struct objc_method`).
    pub struct Method;
}

// SAFETY: `AnyObject` is a `#[repr(C)]` align-1 zero-sized opaque wrapper.
unsafe impl RefType for AnyObject {}
// SAFETY: `AnyObject` directly represents an opaque Objective-C object instance.
unsafe impl ObjcObject for AnyObject {}
// SAFETY: `Class` is a `#[repr(C)]` align-1 zero-sized opaque wrapper.
unsafe impl RefType for Class {}
// SAFETY: `Protocol` is a `#[repr(C)]` align-1 zero-sized opaque wrapper.
unsafe impl RefType for Protocol {}

// SAFETY: Registered Objective-C class descriptors are process-global immutable metadata.
unsafe impl Send for Class {}
// SAFETY: Registered Objective-C class descriptors are process-global immutable metadata.
unsafe impl Sync for Class {}

// SAFETY: Objective-C protocol descriptors are process-global immutable metadata.
unsafe impl Send for Protocol {}
// SAFETY: Objective-C protocol descriptors are process-global immutable metadata.
unsafe impl Sync for Protocol {}

// SAFETY: Objective-C ivar descriptors are immutable once a class is registered.
unsafe impl Send for Ivar {}
// SAFETY: Objective-C ivar descriptors are immutable once a class is registered.
unsafe impl Sync for Ivar {}

// SAFETY: Objective-C method descriptors are process-global runtime metadata.
unsafe impl Send for Method {}
// SAFETY: Objective-C method descriptors are process-global runtime metadata.
unsafe impl Sync for Method {}

/// Nullable raw pointer to any Objective-C object (`id`).
pub type Id = *mut AnyObject;

/// Null Objective-C object pointer (`nil`).
pub const NIL: Id = ptr::null_mut();

/// Untyped Objective-C method implementation pointer (`IMP`).
///
/// Must be transmuted to the exact non-variadic `"C-unwind"` signature before
/// invoking or passing through `objc_msgSend`.
pub type Imp = unsafe extern "C-unwind" fn();

/// Non-null interned Objective-C selector (`SEL`).
///
/// `Option<Sel>` has the exact ABI layout of a nullable C `SEL`.
#[repr(transparent)]
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct Sel {
    ptr: NonNull<c_void>,
}

// SAFETY: Objective-C selectors are immutable, process-global interned identifiers.
unsafe impl Send for Sel {}
// SAFETY: Objective-C selectors are immutable, process-global interned identifiers.
unsafe impl Sync for Sel {}

impl Sel {
    /// Wraps a raw `SEL` pointer, returning `None` if null.
    ///
    /// # Safety
    ///
    /// If non-null, `ptr` must be a valid selector returned by the Objective-C
    /// runtime (for example [`sel_registerName`]).
    #[inline]
    pub unsafe fn from_raw(ptr: *const c_void) -> Option<Self> {
        NonNull::new(ptr.cast_mut()).map(|ptr| Self { ptr })
    }

    /// Returns the underlying raw `SEL` pointer.
    #[inline]
    pub const fn as_ptr(self) -> *const c_void {
        self.ptr.as_ptr().cast_const()
    }

    /// Returns the NUL-terminated selector name string.
    #[inline]
    pub fn name(self) -> &'static CStr {
        // SAFETY: `self` is a valid registered selector; `sel_getName` returns
        // a valid, NUL-terminated string living for the duration of the process.
        unsafe { CStr::from_ptr(sel_getName(self)) }
    }
}

/// Objective-C `BOOL` on Apple targets where `__OBJC_BOOL_IS_BOOL` is 1 (`_Bool`).
///
/// Covers `aarch64` (macOS, iOS, iOS simulator, Catalyst, tvOS, visionOS,
/// watchOS), 64-bit iOS simulator (`x86_64-apple-ios` without `macabi`),
/// 64-bit tvOS simulator, and watchOS.
#[cfg(any(
    target_arch = "aarch64",
    all(
        target_os = "ios",
        target_pointer_width = "64",
        not(target_abi = "macabi")
    ),
    all(target_os = "tvos", target_pointer_width = "64"),
    target_os = "watchos",
))]
pub type BOOL = bool;

/// Objective-C `BOOL` on Apple targets where `__OBJC_BOOL_IS_BOOL` is 0 (`signed char`).
///
/// Covers `x86_64-apple-darwin` and `x86_64-apple-ios-macabi`.
#[cfg(not(any(
    target_arch = "aarch64",
    all(
        target_os = "ios",
        target_pointer_width = "64",
        not(target_abi = "macabi")
    ),
    all(target_os = "tvos", target_pointer_width = "64"),
    target_os = "watchos",
)))]
pub type BOOL = i8;

#[cfg(any(
    target_arch = "aarch64",
    all(
        target_os = "ios",
        target_pointer_width = "64",
        not(target_abi = "macabi")
    ),
    all(target_os = "tvos", target_pointer_width = "64"),
    target_os = "watchos",
))]
mod bool_helpers {
    use super::BOOL;

    /// Objective-C `YES`.
    pub const YES: BOOL = true;

    /// Objective-C `NO`.
    pub const NO: BOOL = false;

    /// Converts a Rust `bool` to Objective-C [`BOOL`].
    #[inline]
    pub const fn objc_bool(value: bool) -> BOOL {
        value
    }

    /// Converts an Objective-C [`BOOL`] to a Rust `bool`.
    #[inline]
    pub const fn from_objc_bool(value: BOOL) -> bool {
        value
    }
}

#[cfg(not(any(
    target_arch = "aarch64",
    all(
        target_os = "ios",
        target_pointer_width = "64",
        not(target_abi = "macabi")
    ),
    all(target_os = "tvos", target_pointer_width = "64"),
    target_os = "watchos",
)))]
mod bool_helpers {
    use super::BOOL;

    /// Objective-C `YES`.
    pub const YES: BOOL = 1;

    /// Objective-C `NO`.
    pub const NO: BOOL = 0;

    /// Converts a Rust `bool` to Objective-C [`BOOL`].
    #[inline]
    pub const fn objc_bool(value: bool) -> BOOL {
        value as BOOL
    }

    /// Converts an Objective-C [`BOOL`] to a Rust `bool`.
    #[inline]
    pub const fn from_objc_bool(value: BOOL) -> bool {
        value != 0
    }
}

pub use bool_helpers::{NO, YES, from_objc_bool, objc_bool};

/// Signed pointer-sized Objective-C integer (`NSInteger`).
pub type NSInteger = isize;

/// Unsigned pointer-sized Objective-C integer (`NSUInteger`).
pub type NSUInteger = usize;

/// CoreGraphics floating-point scalar (`CGFloat`): `f64` on 64-bit targets.
#[cfg(target_pointer_width = "64")]
pub type CGFloat = f64;

/// CoreGraphics floating-point scalar (`CGFloat`): `f32` on 32-bit targets.
#[cfg(target_pointer_width = "32")]
pub type CGFloat = f32;

/// Two-dimensional point (`NSPoint` / `CGPoint`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct NSPoint {
    pub x: CGFloat,
    pub y: CGFloat,
}

impl NSPoint {
    /// Creates a new point.
    #[inline]
    pub const fn new(x: CGFloat, y: CGFloat) -> Self {
        Self { x, y }
    }
}

/// Two-dimensional size (`NSSize` / `CGSize`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct NSSize {
    pub width: CGFloat,
    pub height: CGFloat,
}

impl NSSize {
    /// Creates a new size.
    #[inline]
    pub const fn new(width: CGFloat, height: CGFloat) -> Self {
        Self { width, height }
    }
}

/// Axis-aligned rectangle (`NSRect` / `CGRect`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct NSRect {
    pub origin: NSPoint,
    pub size: NSSize,
}

impl NSRect {
    /// Creates a new rectangle.
    #[inline]
    pub const fn new(origin: NSPoint, size: NSSize) -> Self {
        Self { origin, size }
    }
}

/// CoreGraphics alias for [`NSPoint`].
pub type CGPoint = NSPoint;
/// CoreGraphics alias for [`NSSize`].
pub type CGSize = NSSize;
/// CoreGraphics alias for [`NSRect`].
pub type CGRect = NSRect;

/// Two-dimensional affine transformation matrix (`CGAffineTransform`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CGAffineTransform {
    pub a: CGFloat,
    pub b: CGFloat,
    pub c: CGFloat,
    pub d: CGFloat,
    pub tx: CGFloat,
    pub ty: CGFloat,
}

impl CGAffineTransform {
    /// The identity transform (`a = 1, d = 1`, all other entries `0`).
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    /// Creates a new affine transform matrix.
    #[inline]
    pub const fn new(
        a: CGFloat,
        b: CGFloat,
        c: CGFloat,
        d: CGFloat,
        tx: CGFloat,
        ty: CGFloat,
    ) -> Self {
        Self { a, b, c, d, tx, ty }
    }
}

/// Contiguous range (`NSRange`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct NSRange {
    pub location: NSUInteger,
    pub length: NSUInteger,
}

impl NSRange {
    /// Creates a new range.
    #[inline]
    pub const fn new(location: NSUInteger, length: NSUInteger) -> Self {
        Self { location, length }
    }
}

/// Receiver descriptor passed to `objc_msgSendSuper` and `objc_msgSendSuper_stret`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
#[allow(non_camel_case_types)]
pub struct objc_super {
    /// Instance receiving the message.
    pub receiver: *mut AnyObject,
    /// Superclass at which method lookup begins.
    pub super_class: *const Class,
}

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    pub fn objc_getClass(name: *const c_char) -> *const Class;
    pub fn objc_lookUpClass(name: *const c_char) -> *const Class;
    pub fn objc_getMetaClass(name: *const c_char) -> *const Class;
    pub fn sel_registerName(name: *const c_char) -> Option<Sel>;
    pub fn sel_getName(sel: Sel) -> *const c_char;
    pub fn objc_allocateClassPair(
        superclass: *const Class,
        name: *const c_char,
        extra_bytes: usize,
    ) -> *mut Class;
    pub fn objc_registerClassPair(cls: *mut Class);
    pub fn objc_disposeClassPair(cls: *mut Class);
    pub fn class_addMethod(cls: *mut Class, name: Sel, imp: Imp, types: *const c_char) -> BOOL;
    pub fn class_addIvar(
        cls: *mut Class,
        name: *const c_char,
        size: usize,
        alignment: u8,
        types: *const c_char,
    ) -> BOOL;
    pub fn class_addProtocol(cls: *mut Class, protocol: *const Protocol) -> BOOL;
    pub fn class_getInstanceVariable(cls: *const Class, name: *const c_char) -> *const Ivar;
    pub fn class_getName(cls: *const Class) -> *const c_char;
    pub fn class_getSuperclass(cls: *const Class) -> *const Class;
    pub fn objc_getProtocol(name: *const c_char) -> *const Protocol;
    pub fn object_getClass(obj: *const AnyObject) -> *const Class;
    pub fn object_getInstanceVariable(
        obj: *const AnyObject,
        name: *const c_char,
        out_value: *mut *const c_void,
    ) -> *const Ivar;
    pub fn ivar_getOffset(ivar: *const Ivar) -> isize;
}

#[link(name = "objc", kind = "dylib")]
unsafe extern "C-unwind" {
    pub fn objc_retain(obj: *mut AnyObject) -> *mut AnyObject;
    pub fn objc_release(obj: *mut AnyObject);
    pub fn objc_autorelease(obj: *mut AnyObject) -> *mut AnyObject;
    pub fn objc_initWeak(location: *mut *mut AnyObject, obj: *mut AnyObject) -> *mut AnyObject;
    pub fn objc_loadWeakRetained(location: *mut *mut AnyObject) -> *mut AnyObject;
    pub fn objc_destroyWeak(location: *mut *mut AnyObject);
    pub fn objc_autoreleasePoolPush() -> *mut c_void;
    pub fn objc_autoreleasePoolPop(pool: *mut c_void);
    pub fn objc_msgSend();
    pub fn objc_msgSendSuper();
    #[cfg(not(target_arch = "aarch64"))]
    pub fn objc_msgSend_stret();
    #[cfg(not(target_arch = "aarch64"))]
    pub fn objc_msgSendSuper_stret();
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    pub fn objc_msgSend_fpret();
    #[cfg(target_arch = "x86_64")]
    pub fn objc_msgSend_fp2ret();
}

/// Returns the `objc_msgSend` entry point required by the target ABI for
/// return type `R`.
#[inline]
pub fn msg_send_fn<R>() -> Imp {
    #[cfg(target_arch = "aarch64")]
    {
        objc_msgSend
    }
    #[cfg(target_arch = "x86_64")]
    {
        // System V AMD64 ABI returns values <= 16 bytes (including f32/f64 in
        // xmm0) in registers via `objc_msgSend` and larger aggregates via a
        // hidden `sret` pointer in `rdi` using `objc_msgSend_stret`.
        // `objc_msgSend_fpret` is only used for x87 80-bit `long double`.
        if const { mem::size_of::<R>() > 16 } {
            objc_msgSend_stret as Imp
        } else {
            objc_msgSend as Imp
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        compile_error!("rune-objc only supports aarch64 and x86_64 Apple targets");
    }
}

/// Returns the `objc_msgSendSuper` entry point required by the target ABI for
/// return type `R`.
#[inline]
pub fn msg_send_super_fn<R>() -> Imp {
    #[cfg(target_arch = "aarch64")]
    {
        objc_msgSendSuper
    }
    #[cfg(target_arch = "x86_64")]
    {
        if const { mem::size_of::<R>() > 16 } {
            objc_msgSendSuper_stret as Imp
        } else {
            objc_msgSendSuper as Imp
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        compile_error!("rune-objc only supports aarch64 and x86_64 Apple targets");
    }
}
