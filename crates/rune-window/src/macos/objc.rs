//! Shared `rune-objc` subclassing helpers, type-encoding constants, and owner-thread `-dealloc`
//! support for `rune-window`'s macOS AppKit backend.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use rune_objc::app_kit::NSWindowStyleMask;
use rune_objc::foundation::NSThread;
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, BOOL, Class, ClassBuilder, NSString, ObjcObject, Retained, Sel, from_objc_bool,
    msg_send,
};

pub(crate) const IVAR_NAME: &CStr = c"_rune_ivars";

#[cfg(target_arch = "aarch64")]
pub(crate) const ENC_BOOL_0: &CStr = c"B@:";
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const ENC_BOOL_0: &CStr = c"c@:";

#[cfg(target_arch = "aarch64")]
pub(crate) const ENC_BOOL_OBJ: &CStr = c"B@:@";
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const ENC_BOOL_OBJ: &CStr = c"c@:@";

#[cfg(target_arch = "aarch64")]
pub(crate) const ENC_BOOL_SEL: &CStr = c"B@::";
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const ENC_BOOL_SEL: &CStr = c"c@::";

#[cfg(target_arch = "aarch64")]
pub(crate) const ENC_BOOL_OBJ_BOOL: &CStr = c"B@:@B";
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const ENC_BOOL_OBJ_BOOL: &CStr = c"c@:@c";

#[cfg(target_arch = "aarch64")]
pub(crate) const ENC_BOOL_OBJ_OBJ_BLK: &CStr = c"B@:@@@?";
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const ENC_BOOL_OBJ_OBJ_BLK: &CStr = c"c@:@@@?";

pub(crate) const ENC_VOID_0: &CStr = c"v@:";
pub(crate) const ENC_VOID_1: &CStr = c"v@:@";
pub(crate) const ENC_VOID_2: &CStr = c"v@:@@";
pub(crate) const ENC_VOID_4_KVO: &CStr = c"v@:@@@^v";
pub(crate) const ENC_VOID_SEL: &CStr = c"v@::";
pub(crate) const ENC_VOID_RECT: &CStr = c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}";
pub(crate) const ENC_VOID_OBJ_RANGE: &CStr = c"v@:@{_NSRange=QQ}";
pub(crate) const ENC_VOID_OBJ_RANGE_RANGE: &CStr = c"v@:@{_NSRange=QQ}{_NSRange=QQ}";
pub(crate) const ENC_OBJ_0: &CStr = c"@@:";
pub(crate) const ENC_OBJ_1: &CStr = c"@@:@";
pub(crate) const ENC_OBJ_PT: &CStr = c"@@:{CGPoint=dd}";
pub(crate) const ENC_OBJ_RANGE_RANGEPTR: &CStr = c"@@:{_NSRange=QQ}^{_NSRange=QQ}";
pub(crate) const ENC_USIZE_OBJ: &CStr = c"Q@:@";
pub(crate) const ENC_USIZE_OBJ_USIZE: &CStr = c"Q@:@Q";
pub(crate) const ENC_USIZE_PT: &CStr = c"Q@:{CGPoint=dd}";
pub(crate) const ENC_RANGE_0: &CStr = c"{_NSRange=QQ}@:";
pub(crate) const ENC_RECT_RANGE_RANGEPTR: &CStr =
    c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{_NSRange=QQ}^{_NSRange=QQ}";

/// Registers a single `*mut c_void` ivar slot (`_rune_ivars`) for heap-boxed Rust subclass state.
pub(crate) fn add_ivars_slot(builder: &mut ClassBuilder) {
    // SAFETY: `_rune_ivars` stores a raw `*mut c_void` pointer to a `Box<T>` (not an ObjC object),
    // so the `^v` encoding keeps the runtime from tracing it as an object reference.
    unsafe {
        assert!(builder.add_ivar::<*mut c_void>(IVAR_NAME, c"^v"), "add _rune_ivars ivar");
    }
}

/// Declares conformance to the named Objective-C protocol when loaded in the runtime.
pub(crate) fn add_protocol(builder: &mut ClassBuilder, name: &CStr) {
    // SAFETY: `name` is a valid NUL-terminated C string; `objc_getProtocol` returns null or a
    // process-lifetime protocol descriptor.
    let proto = unsafe { objc_getProtocol(name.as_ptr()) };
    // SAFETY: Any non-null pointer from `objc_getProtocol` is valid for `'static`.
    let proto = unsafe { proto.as_ref() };
    if let Some(proto) = proto {
        builder.add_protocol(proto);
    }
}

/// Boxes `value` and stores its pointer in `_rune_ivars` at byte `offset` inside `obj`.
///
/// # Safety
///
/// `obj` must be a freshly allocated, non-null instance with a `*mut T` ivar at `offset`.
#[inline]
pub(crate) unsafe fn write_ivars<T>(obj: *mut AnyObject, offset: isize, value: T) {
    let raw = Box::into_raw(Box::new(value));
    // SAFETY: Caller guarantees `obj` owns an aligned `*mut T` ivar slot at `offset`.
    unsafe { obj.cast::<u8>().offset(offset).cast::<*mut T>().write(raw) };
}

/// Reads a shared reference to the boxed ivars stored at byte `offset`, or `None` if uninitialized
/// or already cleared by `-dealloc`.
///
/// # Safety
///
/// `obj` must be a live, non-null instance whose class stores a `*mut T` ivar at `offset`, and
/// the returned reference must not outlive `obj` (or its `-dealloc`).
#[inline]
pub(crate) unsafe fn read_ivars<'a, T>(obj: *const AnyObject, offset: isize) -> Option<&'a T> {
    // SAFETY: Caller guarantees `obj` is a live instance with a `*mut T` ivar at `offset`.
    let raw = unsafe { obj.cast::<u8>().offset(offset).cast::<*mut T>().read() };
    // SAFETY: When non-null, `raw` points to a live `Box<T>` allocated in `write_ivars`.
    unsafe { raw.as_ref() }
}

/// Atomically swaps null into the `_rune_ivars` slot at `offset` and returns the prior pointer.
///
/// # Safety
///
/// Must be called from `-dealloc` with unique access to `obj`'s ivar slot at `offset`.
#[inline]
pub(crate) unsafe fn take_ivars<T>(obj: *mut AnyObject, offset: isize) -> *mut T {
    // SAFETY: Caller is executing `-dealloc` on `obj` with a `*mut T` ivar at `offset`.
    unsafe { ptr::replace(obj.cast::<u8>().offset(offset).cast::<*mut T>(), ptr::null_mut()) }
}

/// Drops a boxed ivar struct on the main thread so non-atomic `Rc`/`Weak`/`RefCell` state never
/// drops off-thread when AppKit releases the final Objective-C reference from a worker thread.
///
/// # Safety
///
/// `raw` must be a non-null pointer produced by `Box::into_raw` with unique ownership transferred
/// to this call.
pub(crate) unsafe fn drop_ivars_on_main<T: 'static>(raw: *mut T) {
    extern "C" fn drop_boxed<T: 'static>(ptr: *mut c_void) {
        // SAFETY: `ptr` is the uniquely owned `Box<T>` handed to `dispatch_async_f`, delivered
        // exactly once on the main queue.
        let boxed = unsafe { Box::from_raw(ptr.cast::<T>()) };
        if catch_unwind(AssertUnwindSafe(move || drop(boxed))).is_err() {
            eprintln!("rune-window: panic while dropping macOS subclass ivars on main queue");
        }
    }

    if NSThread::is_main_thread() {
        // SAFETY: Unique ownership transferred and executing on the main thread.
        unsafe { drop(Box::from_raw(raw)) };
    } else {
        // SAFETY: `_dispatch_main_q` outlives the process; `drop_boxed` frees `raw` once.
        unsafe {
            super::ffi::dispatch_async_f(
                &raw const super::ffi::_dispatch_main_q,
                raw.cast::<c_void>(),
                drop_boxed::<T>,
            );
        }
    }
}

#[inline]
pub(crate) fn class_responds_to(cls: &Class, selector: Sel) -> bool {
    // SAFETY: `cls` is a registered Objective-C class; `respondsToSelector:` returns `BOOL`.
    let ok: BOOL = unsafe { msg_send![cls, respondsToSelector: selector] };
    from_objc_bool(ok)
}

#[inline]
pub(crate) fn obj_responds_to(obj: &AnyObject, selector: Sel) -> bool {
    // SAFETY: `obj` is a live Objective-C object; `respondsToSelector:` returns `BOOL`.
    let ok: BOOL = unsafe { msg_send![obj, respondsToSelector: selector] };
    from_objc_bool(ok)
}

#[inline]
pub(crate) fn is_kind_of(obj: &AnyObject, cls: &Class) -> bool {
    // SAFETY: `obj` is a live Objective-C object and `cls` is registered.
    let ok: BOOL = unsafe { msg_send![obj, isKindOfClass: ptr::from_ref(cls)] };
    from_objc_bool(ok)
}

#[inline]
pub(crate) fn down_ref<'a, T: ObjcObject>(obj: &'a AnyObject, cls: &Class) -> Option<&'a T> {
    if is_kind_of(obj, cls) {
        // SAFETY: Verified `isKindOfClass:` returned true for `cls` matching `T`.
        let cast = unsafe { &*ptr::from_ref(obj).cast::<T>() };
        Some(cast)
    } else {
        None
    }
}

#[inline]
pub(crate) fn retain_obj<T: ObjcObject>(obj: &T) -> Retained<T> {
    // SAFETY: `obj` is a live Objective-C object.
    unsafe { Retained::retain_raw(ptr::from_ref(obj).cast_mut()) }
        .expect("objc_retain returned NULL for a live object")
}

/// Retains an immutable framework-exported `NSString *` constant.
///
/// # Safety
///
/// `raw` must be a non-null pointer to a valid `NSString` instance (such as an AppKit extern).
#[inline]
pub(crate) unsafe fn retain_static_str(raw: *const AnyObject) -> NSString {
    // SAFETY: Forwarded from caller.
    unsafe { NSString::retain_ptr(raw) }.expect("framework NSString constant was NULL")
}

#[inline]
pub(crate) fn set_style_flag(mask: &mut NSWindowStyleMask, flag: NSWindowStyleMask, on: bool) {
    if on {
        *mask |= flag;
    } else {
        *mask &= !flag;
    }
}

/// Defines a `#[repr(C)]` align-1 zero-sized opaque Objective-C subclass wrapper implementing
/// `RefType`, `ObjcObject`, `Deref<Target = $super>`, and pointer/retain helpers.
macro_rules! impl_objc_subclass {
    ($name:ident => $super:ty) => {
        #[repr(C)]
        pub(crate) struct $name {
            _priv: [u8; 0],
            _opaque: ::core::cell::UnsafeCell<
                ::core::marker::PhantomData<(
                    *const ::core::cell::UnsafeCell<()>,
                    ::core::marker::PhantomPinned,
                )>,
            >,
        }

        // SAFETY: `$name` is a `#[repr(C)]` align-1 zero-sized opaque Objective-C wrapper.
        unsafe impl ::rune_objc::RefType for $name {}
        // SAFETY: `$name` instances are valid Objective-C subclass instances of `$super`.
        unsafe impl ::rune_objc::ObjcObject for $name {}

        impl ::core::ops::Deref for $name {
            type Target = $super;

            #[inline]
            fn deref(&self) -> &$super {
                // SAFETY: `$name` subclasses `$super`; both are align-1 opaque wrappers.
                unsafe { &*::core::ptr::from_ref(self).cast::<$super>() }
            }
        }

        impl ::core::fmt::Debug for $name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                write!(f, "{}({:p})", stringify!($name), self)
            }
        }

        #[allow(dead_code)]
        impl $name {
            #[inline]
            pub(crate) const fn as_ptr(&self) -> *mut Self {
                ::core::ptr::from_ref(self).cast_mut()
            }

            #[inline]
            pub(crate) const fn as_objc_ptr(&self) -> *mut ::rune_objc::AnyObject {
                ::core::ptr::from_ref(self).cast_mut().cast()
            }

            #[inline]
            pub(crate) fn as_any_object(&self) -> &::rune_objc::AnyObject {
                // SAFETY: `$name` and `AnyObject` are both align-1 zero-sized opaque wrappers.
                unsafe { &*::core::ptr::from_ref(self).cast::<::rune_objc::AnyObject>() }
            }

            #[inline]
            pub(crate) fn retain(&self) -> ::rune_objc::Retained<Self> {
                crate::macos::objc::retain_obj(self)
            }

            #[inline]
            pub(crate) fn downcast_ref(obj: &::rune_objc::AnyObject) -> Option<&Self> {
                crate::macos::objc::down_ref(obj, Self::class())
            }
        }
    };
}
pub(crate) use impl_objc_subclass;

/// Transmutes an `extern "C-unwind"` IMP matching `$ty` and registers it on `$builder`.
/// Must be called inside an `unsafe` block whose safety comment covers the selector ABI.
macro_rules! add_m {
    ($builder:expr, $sel:expr, $func:expr, $ty:ty, $enc:expr) => {{
        let imp: ::rune_objc::Imp = ::core::mem::transmute::<$ty, ::rune_objc::Imp>($func);
        assert!($builder.add_method($sel, imp, $enc), "failed to register Objective-C method");
    }};
}
pub(crate) use add_m;
