//! Scoped builder for defining and registering Objective-C subclasses at
//! runtime, plus instance-variable offset helpers and idempotent `OnceLock`
//! registration.

use core::ffi::CStr;
use core::mem::{ManuallyDrop, align_of, size_of};
use core::ptr::{self, NonNull};
use std::sync::OnceLock;

use crate::runtime::{
    AnyObject, Class, Imp, Protocol, Sel, class_addIvar, class_addMethod, class_addProtocol,
    class_getInstanceVariable, from_objc_bool, ivar_getOffset, objc_allocateClassPair,
    objc_disposeClassPair, objc_lookUpClass, objc_registerClassPair, object_getClass,
};

/// Scoped wrapper around an unregistered Objective-C class pair.
///
/// Call [`ClassBuilder::register`] to finalize the class and obtain a
/// `&'static Class`. If dropped before `register` is called, `Drop` cleans up
/// the pair with `objc_disposeClassPair`.
pub struct ClassBuilder {
    cls: NonNull<Class>,
}

impl ClassBuilder {
    /// Allocates a new subclass of `superclass` named `name`.
    ///
    /// Returns `None` if a class with `name` already exists or allocation fails.
    #[inline]
    pub fn new(superclass: &Class, name: &CStr) -> Option<Self> {
        // SAFETY: `superclass` is a valid registered class and `name` is
        // NUL-terminated.
        let cls = unsafe { objc_allocateClassPair(ptr::from_ref(superclass), name.as_ptr(), 0) };
        NonNull::new(cls).map(|cls| Self { cls })
    }

    /// Adds an instance method implementation to the class being built.
    ///
    /// Returns `true` if the method was added, or `false` if this class already
    /// defines a method for `sel`.
    ///
    /// # Safety
    ///
    /// `imp` must be a `"C-unwind"` function pointer whose first two arguments
    /// are `(*mut AnyObject, Sel)` and whose remaining arguments and return type
    /// match `types` and every caller's expectation for `sel`.
    #[inline]
    pub unsafe fn add_method(&mut self, sel: Sel, imp: Imp, types: &CStr) -> bool {
        // SAFETY: `self.cls` is an allocated, unregistered class pair and
        // `types` is NUL-terminated; caller ensures `imp` matches `types`.
        let added = unsafe { class_addMethod(self.cls.as_ptr(), sel, imp, types.as_ptr()) };
        from_objc_bool(added)
    }

    /// Adds a class method implementation to the metaclass of the class being
    /// built.
    ///
    /// Returns `true` if added, or `false` if already defined or metaclass
    /// lookup fails.
    ///
    /// # Safety
    ///
    /// Same ABI requirements as [`Self::add_method`], except the first argument
    /// passed to `imp` is the class object (`*const Class` / `*mut AnyObject`).
    #[inline]
    pub unsafe fn add_class_method(&mut self, sel: Sel, imp: Imp, types: &CStr) -> bool {
        // SAFETY: `self.cls` is a valid class pair allocated by `objc_allocateClassPair`.
        let meta = unsafe { object_getClass(self.cls.as_ptr().cast::<AnyObject>()) };
        if meta.is_null() {
            return false;
        }
        // SAFETY: `meta` is the mutable unregistered metaclass of `self.cls`.
        let added = unsafe { class_addMethod(meta.cast_mut(), sel, imp, types.as_ptr()) };
        from_objc_bool(added)
    }

    /// Adds an instance variable with layout matching `T` and Objective-C type
    /// encoding `types`.
    ///
    /// Returns `true` if the ivar was added.
    ///
    /// # Safety
    ///
    /// `types` must accurately describe `T` to the Objective-C runtime (for
    /// example, do not pass an object encoding for a non-object value).
    #[inline]
    pub unsafe fn add_ivar<T>(&mut self, name: &CStr, types: &CStr) -> bool {
        // `class_addIvar` expects `log2(alignment)`; `align_of::<T>()` is a
        // non-zero power of two, so `trailing_zeros()` fits in `u8`.
        let align_log2 = align_of::<T>().trailing_zeros() as u8;
        // SAFETY: Forwarded from caller; size and log2 alignment match `T`.
        unsafe { self.add_ivar_raw(name, size_of::<T>(), align_log2, types) }
    }

    /// Adds an instance variable with explicit `size` (bytes), `align_log2`
    /// (`log2` of alignment in bytes), and Objective-C type encoding `types`.
    ///
    /// # Safety
    ///
    /// `size`, `align_log2`, and `types` must be consistent with how callers
    /// access the ivar storage and with Objective-C runtime expectations.
    #[inline]
    pub unsafe fn add_ivar_raw(
        &mut self,
        name: &CStr,
        size: usize,
        align_log2: u8,
        types: &CStr,
    ) -> bool {
        // SAFETY: `self.cls` is an allocated, unregistered class pair, and
        // `name` and `types` are valid NUL-terminated C strings.
        let added = unsafe {
            class_addIvar(
                self.cls.as_ptr(),
                name.as_ptr(),
                size,
                align_log2,
                types.as_ptr(),
            )
        };
        from_objc_bool(added)
    }

    /// Declares conformance to `protocol`.
    ///
    /// Returns `true` if added, or `false` if the class already conforms.
    #[inline]
    pub fn add_protocol(&mut self, protocol: &Protocol) -> bool {
        // SAFETY: `self.cls` is a valid class pair and `protocol` is a valid
        // protocol descriptor.
        let added = unsafe { class_addProtocol(self.cls.as_ptr(), ptr::from_ref(protocol)) };
        from_objc_bool(added)
    }

    /// Registers the class with the Objective-C runtime and returns it.
    #[inline]
    pub fn register(self) -> &'static Class {
        let this = ManuallyDrop::new(self);
        let ptr = this.cls.as_ptr();
        // SAFETY: `ptr` was allocated by `objc_allocateClassPair` and has not
        // yet been registered or disposed.
        unsafe { objc_registerClassPair(ptr) };
        // SAFETY: Once registered, the class remains live for the rest of the
        // process (`ClassBuilder` never disposes a registered class).
        unsafe { &*ptr }
    }
}

impl Drop for ClassBuilder {
    fn drop(&mut self) {
        // SAFETY: `register` wraps `self` in `ManuallyDrop`, so `Drop` only runs
        // on an unregistered class pair with zero instances.
        unsafe { objc_disposeClassPair(self.cls.as_ptr()) };
    }
}

/// Registers `name` as a subclass of `superclass` at most once per `slot`.
///
/// Pass a dedicated `static OnceLock<&'static Class>` per class name. If a
/// class with `name` is already registered (for instance via a separate slot),
/// returns the existing class without invoking `configure`.
///
/// # Panics
///
/// Panics if `objc_allocateClassPair` returns null and `objc_lookUpClass` does
/// not find an existing class named `name`.
pub fn register_once<F>(
    slot: &'static OnceLock<&'static Class>,
    superclass: &'static Class,
    name: &CStr,
    configure: F,
) -> &'static Class
where
    F: FnOnce(&mut ClassBuilder),
{
    *slot.get_or_init(|| {
        if let Some(mut builder) = ClassBuilder::new(superclass, name) {
            configure(&mut builder);
            builder.register()
        } else {
            // SAFETY: `name` is a valid, NUL-terminated C string.
            let existing = unsafe { objc_lookUpClass(name.as_ptr()) };
            // SAFETY: Any non-null pointer from `objc_lookUpClass` is a
            // registered, process-global class valid for `'static`.
            unsafe { existing.as_ref() }.unwrap_or_else(|| {
                panic!("failed to allocate or look up Objective-C class {name:?}")
            })
        }
    })
}

/// Returns the byte offset of instance variable `name` on `cls`, or `None` if
/// absent.
#[inline]
pub fn ivar_offset(cls: &Class, name: &CStr) -> Option<isize> {
    // SAFETY: `cls` is a valid Objective-C class and `name` is NUL-terminated.
    let ivar = unsafe { class_getInstanceVariable(ptr::from_ref(cls), name.as_ptr()) };
    if ivar.is_null() {
        return None;
    }
    // SAFETY: `ivar` is non-null and came from `class_getInstanceVariable`.
    Some(unsafe { ivar_getOffset(ivar) })
}

/// Returns a raw mutable pointer to instance variable `name` inside `obj`, or
/// `None` if `obj` is null or does not have that instance variable.
///
/// # Safety
///
/// If non-null, `obj` must point to a valid Objective-C instance whose instance
/// variable `name` (if present) has size and alignment compatible with `T`.
#[inline]
pub unsafe fn ivar_ptr_mut<T>(obj: *mut AnyObject, name: &CStr) -> Option<*mut T> {
    if obj.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `obj` is a valid non-null Objective-C object.
    let cls = unsafe { object_getClass(obj) };
    if cls.is_null() {
        return None;
    }
    // SAFETY: `cls` is non-null and `name` is NUL-terminated.
    let ivar = unsafe { class_getInstanceVariable(cls, name.as_ptr()) };
    if ivar.is_null() {
        return None;
    }
    // SAFETY: `ivar` is non-null; `ivar_getOffset` yields the byte offset of
    // the ivar within `obj`'s runtime-allocated storage.
    let offset = unsafe { ivar_getOffset(ivar) };
    // SAFETY: `offset` lies within `obj`'s allocation, preserving provenance.
    Some(unsafe { obj.cast::<u8>().offset(offset).cast::<T>() })
}
