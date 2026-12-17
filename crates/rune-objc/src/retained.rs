//! RAII ownership for Objective-C objects ([`Retained`]), zeroing weak
//! references ([`Weak`]), and unwind-safe autorelease pool scoping
//! ([`autoreleasepool`]).

use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::fmt;
use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::ops::Deref;
use core::ptr::{self, NonNull};
use std::boxed::Box;

use crate::runtime::{
    AnyObject, ObjcObject, RefType, objc_autorelease, objc_autoreleasePoolPop,
    objc_autoreleasePoolPush, objc_destroyWeak, objc_initWeak, objc_loadWeakRetained, objc_release,
    objc_retain,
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

/// Zeroing weak reference to an Objective-C object.
///
/// The weak-pointer slot registered with `objc_initWeak` is heap-allocated and
/// kept at a fixed address for the entire lifetime of this `Weak<T>` so moving
/// a `Weak<T>` value never moves the address stored in `libobjc`'s global weak
/// side table. On [`Drop`], `objc_destroyWeak` unregisters the slot before the
/// heap allocation is freed.
///
/// Guaranteed to have the same layout as a single non-null pointer, so
/// `Option<Weak<T>>` uses the null-pointer optimization.
#[repr(transparent)]
pub struct Weak<T> {
    /// Heap-pinned weak slot allocated via `Box::into_raw` so moving `Weak<T>`
    /// never invalidates the address tracked by `libobjc`. Held as `NonNull`
    /// rather than `Box` to avoid asserting exclusive aliasing while `libobjc`
    /// zeroes the slot concurrently under its side-table lock.
    slot: NonNull<UnsafeCell<*mut AnyObject>>,
    _marker: PhantomData<Retained<T>>,
}

impl<T> Weak<T> {
    /// Allocates an empty weak reference whose [`Self::load`] always returns
    /// `None`.
    #[inline]
    pub fn empty() -> Self {
        // SAFETY: Passing null initializes an empty weak slot without touching
        // any Objective-C object.
        unsafe { Self::from_raw(ptr::null_mut()) }
    }

    /// Creates a weak reference from a raw, nullable Objective-C object
    /// pointer. Returns an empty weak reference when `ptr` is null.
    ///
    /// # Safety
    ///
    /// If non-null, `ptr` must point to a valid Objective-C object of type `T`
    /// that remains alive (or is being safely deallocated under ARC weak-table
    /// rules) for the duration of `objc_initWeak`, and must support weak
    /// references (`allowsWeakReference`). If `T: RefType`, `ptr` must satisfy
    /// [`RefType`]'s borrowing invariant when loaded.
    #[inline]
    pub unsafe fn from_raw(ptr: *mut T) -> Self {
        let raw = Box::into_raw(Box::new(UnsafeCell::new(ptr::null_mut::<AnyObject>())));
        // SAFETY: `raw` is a freshly allocated, aligned, non-null heap slot
        // initialized to null; `UnsafeCell::raw_get` yields its `*mut *mut AnyObject`
        // address without creating an intermediate reference. Caller guarantees
        // `ptr` is null or a valid Objective-C object of type `T`.
        let _ = unsafe { objc_initWeak(UnsafeCell::raw_get(raw), ptr.cast::<AnyObject>()) };
        // SAFETY: `Box::into_raw` never returns null.
        let slot = unsafe { NonNull::new_unchecked(raw) };
        Self {
            slot,
            _marker: PhantomData,
        }
    }

    /// Atomically loads and retains the referenced object via
    /// `objc_loadWeakRetained`, returning `None` if it is empty or has been
    /// deallocated (or has begun deallocation).
    #[inline]
    pub fn load(&self) -> Option<Retained<T>> {
        // SAFETY: `self.slot` points to a live heap slot initialized by
        // `objc_initWeak` and not yet destroyed; `objc_loadWeakRetained`
        // returns null or a `+1` retained pointer of type `T`.
        let raw = unsafe { objc_loadWeakRetained(UnsafeCell::raw_get(self.slot.as_ptr())) };
        // SAFETY: `raw` is null or a `+1` retained `T` instance.
        unsafe { Retained::from_retained(raw.cast::<T>()) }
    }
}

impl<T: ObjcObject> Weak<T> {
    /// Creates a weak reference to a borrowed Objective-C object `obj`.
    ///
    /// Restricted to [`ObjcObject`] so CoreFoundation-only wrappers (such as
    /// `CVDisplayLink`) cannot be passed here. Calling this on a class whose
    /// `allowsWeakReference` returns `NO` (such as `NSFont`) aborts in
    /// `libobjc`, matching Objective-C `__weak` semantics.
    #[inline]
    pub fn new(obj: &T) -> Self {
        // SAFETY: `obj` is a valid live borrowed Objective-C instance of `T`
        // for the duration of `objc_initWeak`.
        unsafe { Self::from_raw(ptr::from_ref(obj).cast_mut()) }
    }

    /// Creates a weak reference to an Objective-C object owned by `obj`.
    ///
    /// Restricted to [`ObjcObject`] so erased or CoreFoundation-only `Retained`
    /// handles are rejected at compile time. Calling this on a class whose
    /// `allowsWeakReference` returns `NO` (such as `NSFont`) aborts in
    /// `libobjc`, matching Objective-C `__weak` semantics.
    #[inline]
    pub fn from_retained(obj: &Retained<T>) -> Self {
        // SAFETY: `obj` keeps the underlying `T` Objective-C instance alive for
        // the entire `objc_initWeak` call.
        unsafe { Self::from_raw(obj.as_ptr()) }
    }
}

impl<T> Clone for Weak<T> {
    #[inline]
    fn clone(&self) -> Self {
        match self.load() {
            // SAFETY: `self` was constructed from a valid Objective-C object of
            // type `T`, and `strong` keeps it alive across `objc_initWeak`.
            Some(strong) => unsafe { Self::from_raw(strong.as_ptr()) },
            None => Self::empty(),
        }
    }
}

impl<T> Default for Weak<T> {
    #[inline]
    fn default() -> Self {
        Self::empty()
    }
}

impl<T> Drop for Weak<T> {
    #[inline]
    fn drop(&mut self) {
        let raw = self.slot.as_ptr();
        // SAFETY: `raw` is the heap-pinned slot allocated by `Box::into_raw`
        // and initialized by `objc_initWeak`. `objc_destroyWeak` removes the
        // address from `libobjc`'s global weak side table under its internal
        // lock before `Box::from_raw` frees the allocation.
        unsafe {
            objc_destroyWeak(UnsafeCell::raw_get(raw));
            drop(Box::from_raw(raw));
        }
    }
}

impl<T: ObjcObject> From<&Retained<T>> for Weak<T> {
    #[inline]
    fn from(obj: &Retained<T>) -> Self {
        Self::from_retained(obj)
    }
}

impl<T: ObjcObject> From<Retained<T>> for Weak<T> {
    #[inline]
    fn from(obj: Retained<T>) -> Self {
        Self::from_retained(&obj)
    }
}

impl<T: ObjcObject> From<&T> for Weak<T> {
    #[inline]
    fn from(obj: &T) -> Self {
        Self::new(obj)
    }
}

impl<T> fmt::Debug for Weak<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(Weak)")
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
