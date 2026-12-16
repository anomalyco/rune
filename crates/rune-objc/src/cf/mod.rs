//! Minimal `CoreFoundation` ABI types, RAII [`CfRef`], common container and
//! scalar bindings, and a toll-free bridged [`NSString`] helper.

mod objects;
mod string;
mod sys;
mod values;

use core::ffi::c_void;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::mem::ManuallyDrop;
use core::ops::Deref;
use core::ptr::NonNull;

use crate::runtime::RefType;

pub use string::NSString;
pub use sys::*;

/// Owning, reference-counted smart pointer to a CoreFoundation object.
///
/// Calls `CFRetain` on [`Clone`], `CFRelease` on [`Drop`], `CFEqual` on
/// [`PartialEq`], and `CFHash` on [`Hash`].
#[repr(transparent)]
pub struct CfRef<T> {
    ptr: NonNull<T>,
}

impl<T> CfRef<T> {
    /// Adopts a `+1` retained CoreFoundation pointer returned under the Create
    /// or Copy Rule without calling `CFRetain`. Returns `None` if `ptr` is null.
    ///
    /// # Safety
    ///
    /// If non-null, `ptr` must be a valid CoreFoundation object of type `T`
    /// with a `+1` retain count transferred to this `CfRef<T>`. If
    /// `T: RefType`, `ptr` must satisfy [`RefType`]'s borrowing invariant.
    #[inline]
    pub unsafe fn from_create_rule(ptr: *const T) -> Option<Self> {
        NonNull::new(ptr.cast_mut()).map(|ptr| Self { ptr })
    }

    /// Retains a borrowed CoreFoundation pointer returned under the Get Rule
    /// via `CFRetain`. Returns `None` if `ptr` is null.
    ///
    /// # Safety
    ///
    /// If non-null, `ptr` must be a valid CoreFoundation object of type `T`.
    /// If `T: RefType`, `ptr` must satisfy [`RefType`]'s borrowing invariant.
    #[inline]
    pub unsafe fn from_get_rule(ptr: *const T) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `ptr` is a valid non-null CF object.
        let retained = unsafe { CFRetain(ptr.cast::<c_void>()) };
        NonNull::new(retained.cast_mut().cast::<T>()).map(|ptr| Self { ptr })
    }

    /// Returns the raw const pointer without changing the retain count.
    #[inline]
    pub const fn as_ptr(&self) -> *const T {
        self.ptr.as_ptr().cast_const()
    }

    /// Returns the raw mutable pointer without changing the retain count.
    #[inline]
    pub const fn as_mut_ptr(&self) -> *mut T {
        self.ptr.as_ptr()
    }

    /// Returns the pointer erased to `CFTypeRef` (`*const c_void`).
    #[inline]
    pub const fn as_type_ref(&self) -> CFTypeRef {
        self.ptr.as_ptr().cast_const().cast::<c_void>()
    }

    /// Releases Rust ownership without calling `CFRelease` and returns the raw
    /// pointer with its `+1` retain count intact.
    #[must_use]
    #[inline]
    pub fn into_raw(self) -> *const T {
        let this = ManuallyDrop::new(self);
        this.ptr.as_ptr().cast_const()
    }

    /// Casts this owned pointer to another CoreFoundation type without changing
    /// its retain count.
    ///
    /// # Safety
    ///
    /// The underlying object must be a valid instance of `U`. If `U: RefType`,
    /// its pointer must satisfy [`RefType`]'s borrowing invariant.
    #[inline]
    pub unsafe fn cast<U>(self) -> CfRef<U> {
        let this = ManuallyDrop::new(self);
        CfRef {
            ptr: this.ptr.cast::<U>(),
        }
    }

    /// Returns this object's CoreFoundation runtime type ID (`CFGetTypeID`).
    #[inline]
    pub fn type_id(&self) -> CFTypeID {
        // SAFETY: `self` owns a valid non-null CF object.
        unsafe { CFGetTypeID(self.as_type_ref()) }
    }

    /// Returns this object's CoreFoundation hash (`CFHash`).
    #[inline]
    pub fn cf_hash(&self) -> CFHashCode {
        // SAFETY: `self` owns a valid non-null CF object.
        unsafe { CFHash(self.as_type_ref()) }
    }

    /// Compares two CoreFoundation objects with `CFEqual`.
    #[inline]
    pub fn cf_equal<U>(&self, other: &CfRef<U>) -> bool {
        // SAFETY: Both `self` and `other` own valid non-null CF objects.
        unsafe { CFEqual(self.as_type_ref(), other.as_type_ref()) != 0 }
    }
}

impl<T> Clone for CfRef<T> {
    #[inline]
    fn clone(&self) -> Self {
        // SAFETY: `self` owns a valid live CF object.
        let retained = unsafe { CFRetain(self.as_type_ref()) };
        let ptr = NonNull::new(retained.cast_mut().cast::<T>())
            .expect("CFRetain returned NULL for a live object");
        Self { ptr }
    }
}

impl<T> Drop for CfRef<T> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `self` owns a `+1` retain count on `self.ptr`.
        unsafe { CFRelease(self.as_type_ref()) };
    }
}

impl<T> PartialEq for CfRef<T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.cf_equal(other)
    }
}

impl<T> Eq for CfRef<T> {}

impl<T> Hash for CfRef<T> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_usize(self.cf_hash());
    }
}

impl<T: RefType> Deref for CfRef<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: `self.ptr` is non-null and kept alive by `self`'s retain
        // count, and `T: RefType` guarantees it is valid and aligned to borrow
        // as `&T` (erased types such as `c_void` do not implement `RefType`).
        unsafe { self.ptr.as_ref() }
    }
}

impl<T> fmt::Debug for CfRef<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CfRef").field(&self.ptr).finish()
    }
}

impl<T> fmt::Pointer for CfRef<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Pointer::fmt(&self.ptr, f)
    }
}
