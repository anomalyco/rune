//! Shared Objective-C runtime helpers for Rune's UIKit and Foundation subclasses on iOS.
//!
//! Every class Rune adds to the Objective-C runtime (`RuneView`, `RuneTextInput`, the text
//! position, range and selection-rect helpers, and internal delegate classes) is built once into
//! its own `OnceLock` and registered on first use via [`rune_subclass`].

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::OnceLock;

use rune_objc::foundation::NSThread;
use rune_objc::runtime::{ObjcObject, class_getInstanceVariable, objc_getProtocol, object_getClass};
use rune_objc::{
    AnyObject, BOOL, Class, ClassBuilder, NSString, Protocol, Sel, class, from_objc_bool,
    ivar_ptr_mut, lookup_class, msg_send, msg_send_super,
};

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    static _dispatch_main_q: u8;
    fn dispatch_async_f(
        queue: *const u8,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

/// Registers an Objective-C instance method on `$builder` with explicit function-pointer typing.
///
/// Must be invoked inside an `unsafe` block matching `ClassBuilder::add_method`'s safety contract.
macro_rules! add_method {
    ($builder:expr, $sel:expr, $types:expr, $f:expr => $ty:ty) => {{
        let imp: $ty = $f;
        $builder.add_method(
            $sel,
            ::core::mem::transmute::<$ty, ::rune_objc::Imp>(imp),
            $types,
        )
    }};
}
pub(in crate::platform::ios) use add_method;

/// Registers an Objective-C class method on `$builder`'s metaclass with explicit typing.
///
/// Must be invoked inside an `unsafe` block matching `ClassBuilder::add_class_method`'s contract.
macro_rules! add_class_method {
    ($builder:expr, $sel:expr, $types:expr, $f:expr => $ty:ty) => {{
        let imp: $ty = $f;
        $builder.add_class_method(
            $sel,
            ::core::mem::transmute::<$ty, ::rune_objc::Imp>(imp),
            $types,
        )
    }};
}
pub(in crate::platform::ios) use add_class_method;

/// Standard ivar name for boxed Rust state stored on custom Objective-C delegate subclasses.
pub(in crate::platform::ios) const IVARS_SLOT: &CStr = c"_runeIvars";

/// The class `name` subclassing `superclass`, built once by `add` and registered on first use.
///
/// `class` is the caller's own `OnceLock`, so each class keeps a per-call-site static rather
/// than a global map and lock. When the runtime already has the class (a second
/// `UIApplicationMain` relaunch), the existing class is returned instead of building another.
pub(in crate::platform::ios) fn rune_subclass(
    class: &'static OnceLock<&'static Class>,
    name: &CStr,
    superclass: &CStr,
    add: impl FnOnce(&mut ClassBuilder),
) -> &'static Class {
    *class.get_or_init(|| {
        let Some(parent) = lookup_class(superclass) else {
            panic!("rune: Objective-C {} class unavailable on iOS", superclass.to_string_lossy());
        };
        let Some(mut builder) = ClassBuilder::new(parent, name) else {
            return lookup_class(name).unwrap_or(parent);
        };
        add(&mut builder);
        builder.register()
    })
}

/// Looks up a registered Objective-C protocol by NUL-terminated ASCII name.
#[inline]
pub(in crate::platform::ios) fn lookup_protocol(name: &CStr) -> Option<&'static Protocol> {
    // SAFETY: `name` is a valid NUL-terminated C string; non-null protocol pointers are `'static`.
    unsafe { objc_getProtocol(name.as_ptr()).as_ref() }
}

/// Returns `true` if `obj` is non-null and declares instance variable `name`.
#[inline]
pub(in crate::platform::ios) fn has_ivar(obj: &AnyObject, name: &CStr) -> bool {
    // SAFETY: `obj` is a valid Objective-C instance and `name` is NUL-terminated.
    let cls = unsafe { object_getClass(ptr::from_ref(obj)) };
    if cls.is_null() {
        return false;
    }
    // SAFETY: `cls` is non-null and `name` is NUL-terminated.
    unsafe { !class_getInstanceVariable(cls, name.as_ptr()).is_null() }
}

/// Returns `true` if `obj` is an instance of `cls` or a subclass.
#[inline]
pub(in crate::platform::ios) unsafe fn is_kind_of(obj: &AnyObject, cls: &Class) -> bool {
    // SAFETY: caller guarantees `obj` is a live Objective-C object.
    let ok: BOOL = unsafe { msg_send![obj, isKindOfClass: ptr::from_ref(cls)] };
    from_objc_bool(ok)
}

/// Returns `true` if `obj` responds to `selector` (`-[NSObject respondsToSelector:]`).
#[inline]
pub(in crate::platform::ios) unsafe fn responds_to(obj: *const AnyObject, selector: Sel) -> bool {
    if obj.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `obj` is a live Objective-C object.
    let ok: BOOL = unsafe { msg_send![obj, respondsToSelector: selector] };
    from_objc_bool(ok)
}

/// Downcasts `obj` to `&T` after checking `isKindOfClass: cls`.
///
/// # Safety
/// `obj` must be a live Objective-C object and `cls` must correspond to `T`.
#[inline]
pub(in crate::platform::ios) unsafe fn downcast_ref<'a, T: ObjcObject>(
    obj: &'a AnyObject,
    cls: &Class,
) -> Option<&'a T> {
    // SAFETY: caller guarantees `obj` is live and `cls` matches `T`.
    if unsafe { is_kind_of(obj, cls) } {
        // SAFETY: verified instance of `cls`; `T` is a `#[repr(C)]` align-1 ZST wrapper.
        Some(unsafe { &*ptr::from_ref(obj).cast::<T>() })
    } else {
        None
    }
}

/// Copies a nullable `NSString *` pointer into an owned UTF-8 `String`, returning `None` if null.
///
/// # Safety
/// If non-null, `ptr` must point to a valid `NSString` (or `CFString`) instance.
#[inline]
pub(in crate::platform::ios) unsafe fn read_nsstring_opt(ptr: *const AnyObject) -> Option<String> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `ptr` is a valid non-null `NSString *`.
        Some(unsafe { NSString::read_ptr(ptr) })
    }
}

/// Returns `Some(string)` when `obj` is an `NSString` instance, or `None` otherwise.
///
/// # Safety
/// `obj` must be a live Objective-C object.
#[inline]
pub(in crate::platform::ios) unsafe fn read_nsstring_if_kind(obj: &AnyObject) -> Option<String> {
    // SAFETY: caller guarantees `obj` is a live Objective-C object.
    if unsafe { is_kind_of(obj, class!(NSString)) } {
        // SAFETY: `obj` was verified to be an `NSString`.
        Some(unsafe { NSString::read_ptr(ptr::from_ref(obj)) })
    } else {
        None
    }
}

/// Converts an optional shared reference to an Objective-C object into a nullable raw pointer.
#[inline]
pub(in crate::platform::ios) fn opt_obj_ptr<T>(obj: Option<&T>) -> *const T {
    obj.map_or(ptr::null(), ptr::from_ref)
}

/// Reborrows a `rune_objc::AnyObject` reference across a temporary crate-internal FFI boundary
/// that still expects another `#[repr(C)]` align-1 opaque Objective-C object wrapper (e.g.
/// `objc2::runtime::AnyObject`).
///
/// # Safety
/// `U` must be a `#[repr(C)]` align-1 zero-sized opaque wrapper for `struct objc_object` whose
/// borrowing invariants match `AnyObject`.
#[inline]
pub(in crate::platform::ios) unsafe fn bridge_obj_ref<U>(obj: &AnyObject) -> &U {
    // SAFETY: caller guarantees `U` is ABI-identical to `AnyObject`.
    unsafe { &*ptr::from_ref(obj).cast::<U>() }
}

/// Declares the boxed-state [`IVARS_SLOT`] ivar on `builder`.
#[inline]
pub(in crate::platform::ios) fn add_boxed_ivars_slot(builder: &mut ClassBuilder) {
    // SAFETY: `IVARS_SLOT` holds an opaque `*mut c_void` initialized to null by `libobjc`.
    unsafe {
        builder.add_ivar::<*mut c_void>(IVARS_SLOT, c"^v");
    }
}

/// Allocates and `init`s an instance of `cls`, storing `Box::into_raw(Box::new(ivars))` in
/// [`IVARS_SLOT`]. Drops `ivars` without leaking if `alloc`/`init` returns null or the ivar is
/// absent.
///
/// # Safety
/// `cls` must declare [`IVARS_SLOT`] via [`add_boxed_ivars_slot`] and drop it with
/// [`dealloc_boxed_ivars::<T>`] in `-dealloc`.
pub(in crate::platform::ios) unsafe fn alloc_init_with_ivars<T>(
    cls: &Class,
    ivars: T,
) -> Option<rune_objc::Retained<AnyObject>> {
    // SAFETY: `cls` responds to `+alloc` / `-init` and returns `+1` or null.
    let raw: *mut AnyObject = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        msg_send![alloc, init]
    };
    // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
    let obj = unsafe { rune_objc::Retained::from_retained(raw) }?;
    // SAFETY: `IVARS_SLOT` is a declared `*mut c_void` ivar on `cls`.
    if let Some(slot) = unsafe { ivar_ptr_mut::<*mut c_void>(obj.as_ptr(), IVARS_SLOT) } {
        let boxed = Box::into_raw(Box::new(ivars)).cast::<c_void>();
        // SAFETY: `obj` was just initialized and is exclusively owned here.
        unsafe { slot.write(boxed) };
        Some(obj)
    } else {
        None
    }
}

/// Borrows the boxed `T` stored in `obj`'s [`IVARS_SLOT`], or returns `None` if null/absent.
///
/// # Safety
/// `obj` must be null or a live instance whose [`IVARS_SLOT`] holds null or a `Box<T>` pointer
/// stored by [`alloc_init_with_ivars::<T>`], with no concurrent mutable access.
#[inline]
pub(in crate::platform::ios) unsafe fn read_boxed_ivars<'a, T>(
    obj: *mut AnyObject,
) -> Option<&'a T> {
    // SAFETY: caller guarantees `obj` and its `IVARS_SLOT` match `T`.
    let slot = unsafe { ivar_ptr_mut::<*mut c_void>(obj, IVARS_SLOT) }?;
    // SAFETY: `slot` points to a readable initialized `*mut c_void` ivar.
    let raw = unsafe { slot.read() };
    if raw.is_null() {
        None
    } else {
        // SAFETY: `raw` was produced by `Box::into_raw` and remains live until `dealloc`.
        Some(unsafe { &*raw.cast::<T>() })
    }
}

extern "C" fn drop_boxed_on_main<T>(raw: *mut c_void) {
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `raw` was removed once from `IVARS_SLOT` (allocated via `Box::into_raw`) and
        // dispatched to the main queue where the owning `T` was created.
        unsafe { drop(Box::from_raw(raw.cast::<T>())) };
    }));
    if caught.is_err() {
        eprintln!("rune: iOS boxed ivar drop on main queue panicked");
    }
}

/// Drops the boxed `T` stored in `this`'s [`IVARS_SLOT`] on the main thread (clearing the slot
/// first) and forwards `dealloc` to `NSObject`.
///
/// When Objective-C releases the final reference off the main thread, dropping `Box<T>` hops
/// to libdispatch's main queue via `dispatch_async_f` so `!Send` ivars (such as `Rc<RefCell<...>>`
/// or UIKit handles) are never torn down off their owner thread.
///
/// # Safety
/// Must be registered as `dealloc` on a direct subclass of `NSObject` whose [`IVARS_SLOT`] holds
/// null or a `Box<T>` pointer stored by [`alloc_init_with_ivars::<T>`] (created on the main
/// thread or `Send`).
pub(in crate::platform::ios) unsafe extern "C-unwind" fn dealloc_boxed_ivars<T: 'static>(
    this: *mut AnyObject,
    _cmd: Sel,
) {
    if this.is_null() {
        return;
    }
    // SAFETY: `dealloc` runs once when the last retain count drops to zero.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, IVARS_SLOT) {
            let raw = slot.read();
            if !raw.is_null() {
                slot.write(ptr::null_mut());
                if NSThread::is_main_thread() {
                    drop(Box::from_raw(raw.cast::<T>()));
                } else {
                    dispatch_async_f(&raw const _dispatch_main_q, raw, drop_boxed_on_main::<T>);
                }
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}