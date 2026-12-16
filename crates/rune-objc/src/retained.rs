//! RAII ownership for Objective-C objects ([`Retained`]) and unwind-safe
//! autorelease pool scoping ([`autoreleasepool`]).

use core::ffi::c_void;
use core::fmt;
use core::mem::ManuallyDrop;
use core::ops::Deref;
use core::ptr::NonNull;

use crate::runtime::{
    AnyObject, RefType, objc_autorelease, objc_autoreleasePoolPop, objc_autoreleasePoolPush,
    objc_release, objc_retain,
};

/// Owning, reference-counted smart pointer to an Objective-C object.
///
/// Holds a `+1` retain count, increments it on [`Clone`] via `objc_retain`,
/// and decrements it on [`Drop`] via `objc_release`. Guaranteed to have the
/// same layout as `NonNull<T>`, so `Option<Retained<T>>` uses the null-pointer
/// optimization.
#[repr(transparent)]
pub struct Retained<T> {
    ptr: NonNull<T>,
}

impl<T> Retained<T> {
    /// Takes ownership of an already-retained (`+1`) Objective-C pointer without
    /// calling `objc_retain`. Returns `None` if `ptr` is null.
    ///
    /// # Safety
    ///
    /// If non-null, `ptr` must be a valid Objective-C object pointer of type `T`
    /// with a `+1` retain count transferred to this `Retained<T>`. If
    /// `T: RefType`, `ptr` must satisfy [`RefType`]'s borrowing invariant.
    #[inline]
    pub unsafe fn from_retained(ptr: *mut T) -> Option<Self> {
        NonNull::new(ptr).map(|ptr| Self { ptr })
    }

    /// Retains a raw Objective-C pointer via `objc_retain` and takes ownership
    /// of the new retain count. Returns `None` if `ptr` is null.
    ///
    /// # Safety
    ///
    /// If non-null, `ptr` must be a valid Objective-C object pointer of type `T`.
    /// If `T: RefType`, `ptr` must satisfy [`RefType`]'s borrowing invariant.
    #[inline]
    pub unsafe fn retain_raw(ptr: *mut T) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `ptr` is a valid non-null Objective-C object.
        let retained = unsafe { objc_retain(ptr.cast::<AnyObject>()) };
        NonNull::new(retained.cast::<T>()).map(|ptr| Self { ptr })
    }

    /// Releases Rust ownership without calling `objc_release` and returns the
    /// raw pointer with its `+1` retain count intact.
    #[must_use]
    #[inline]
    pub fn into_raw(self) -> *mut T {
        let this = ManuallyDrop::new(self);
        this.ptr.as_ptr()
    }

    /// Returns the underlying raw pointer without changing the retain count.
    #[inline]
    pub const fn as_ptr(&self) -> *mut T {
        self.ptr.as_ptr()
    }

    /// Returns the underlying `NonNull` pointer without changing the retain count.
    #[inline]
    pub const fn as_non_null(&self) -> NonNull<T> {
        self.ptr
    }

    /// Casts this owned pointer to another Objective-C type without changing its
    /// retain count.
    ///
    /// # Safety
    ///
    /// The underlying object must be a valid instance of `U`. If `U: RefType`,
    /// its pointer must satisfy [`RefType`]'s borrowing invariant.
    #[inline]
    pub unsafe fn cast<U>(self) -> Retained<U> {
        let this = ManuallyDrop::new(self);
        Retained {
            ptr: this.ptr.cast::<U>(),
        }
    }

    /// Transfers this object's `+1` retain count to the innermost autorelease
    /// pool via `objc_autorelease` and returns the raw pointer.
    #[inline]
    pub fn autorelease(self) -> *mut T {
        let raw = self.into_raw();
        // SAFETY: `raw` is a valid Objective-C object with an owned `+1` retain
        // count now handed off to `objc_autorelease`.
        unsafe { objc_autorelease(raw.cast::<AnyObject>()) }.cast::<T>()
    }
}

impl<T> Clone for Retained<T> {
    #[inline]
    fn clone(&self) -> Self {
        // SAFETY: `self.ptr` is a valid, live Objective-C object.
        let retained = unsafe { objc_retain(self.ptr.as_ptr().cast::<AnyObject>()) };
        let ptr = NonNull::new(retained.cast::<T>())
            .expect("objc_retain returned NULL for a live object");
        Self { ptr }
    }
}

impl<T> Drop for Retained<T> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `self` owns a `+1` retain count on `self.ptr`.
        unsafe { objc_release(self.ptr.as_ptr().cast::<AnyObject>()) };
    }
}

impl<T: RefType> Deref for Retained<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: `self.ptr` is non-null and kept alive by `self`'s retain
        // count, and `T: RefType` guarantees it is valid and aligned to borrow
        // as `&T` (erased types such as `c_void` do not implement `RefType`).
        unsafe { self.ptr.as_ref() }
    }
}

impl<T> fmt::Debug for Retained<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Retained").field(&self.ptr).finish()
    }
}

impl<T> fmt::Pointer for Retained<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Pointer::fmt(&self.ptr, f)
    }
}

struct PoolGuard(*mut c_void);

impl Drop for PoolGuard {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `self.0` is the token returned by the matching
        // `objc_autoreleasePoolPush` on this thread, and `PoolGuard` is never
        // moved out of `autoreleasepool`, preserving strict LIFO pop order even
        // when unwinding.
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

/// Runs `f` inside a fresh Objective-C autorelease pool.
///
/// The pool is popped via `objc_autoreleasePoolPop` when `f` returns or
/// unwinds from a panic.
#[inline]
pub fn autoreleasepool<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    // SAFETY: `objc_autoreleasePoolPush` is always safe to call and yields a
    // thread-local token popped by `_guard` on scope exit.
    let _guard = PoolGuard(unsafe { objc_autoreleasePoolPush() });
    f()
}
