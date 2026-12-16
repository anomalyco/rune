//! Sealed `Receiver` and `MsgArgs` dispatch traits backing [`crate::msg_send!`]
//! and [`crate::msg_send_super!`].

use core::ffi::c_void;
use core::mem;
use core::ptr::{self, NonNull};

use crate::cf::NSString;
use crate::retained::Retained;

#[cfg(any(feature = "foundation", feature = "quartz-core", feature = "metal"))]
use super::RefType;
use super::{AnyObject, Class, Imp, Sel, msg_send_fn, msg_send_super_fn, objc_super};

mod sealed {
    pub trait Sealed {}
}

/// Values that may be used as the receiver of [`crate::msg_send!`] and
/// [`crate::msg_send_super!`].
///
/// # Safety
///
/// `as_receiver_ptr` must yield a pointer representing a valid Objective-C
/// object or class, or null when messaging `nil` is valid for the target
/// selector and return type.
pub unsafe trait Receiver: sealed::Sealed {
    /// Returns the raw Objective-C object pointer for `self`.
    fn as_receiver_ptr(self) -> *mut AnyObject;
}

impl sealed::Sealed for *mut AnyObject {}
// SAFETY: Raw pointer forwarding; caller of `msg_send!` checks validity.
unsafe impl Receiver for *mut AnyObject {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self
    }
}

impl sealed::Sealed for *const AnyObject {}
// SAFETY: Raw pointer forwarding; caller of `msg_send!` checks validity.
unsafe impl Receiver for *const AnyObject {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self.cast_mut()
    }
}

impl sealed::Sealed for *mut Class {}
// SAFETY: Objective-C classes are valid message receivers.
unsafe impl Receiver for *mut Class {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self.cast()
    }
}

impl sealed::Sealed for *const Class {}
// SAFETY: Objective-C classes are valid message receivers.
unsafe impl Receiver for *const Class {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self.cast_mut().cast()
    }
}

impl sealed::Sealed for *mut c_void {}
// SAFETY: Raw pointer forwarding; caller of `msg_send!` checks validity.
unsafe impl Receiver for *mut c_void {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self.cast()
    }
}

impl sealed::Sealed for *const c_void {}
// SAFETY: Raw pointer forwarding; caller of `msg_send!` checks validity.
unsafe impl Receiver for *const c_void {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self.cast_mut().cast()
    }
}

impl sealed::Sealed for NonNull<AnyObject> {}
// SAFETY: Non-null pointer forwarding; caller of `msg_send!` checks validity.
unsafe impl Receiver for NonNull<AnyObject> {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self.as_ptr()
    }
}

impl sealed::Sealed for NonNull<Class> {}
// SAFETY: Non-null class pointer forwarding; caller of `msg_send!` checks validity.
unsafe impl Receiver for NonNull<Class> {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self.as_ptr().cast()
    }
}

impl sealed::Sealed for &AnyObject {}
// SAFETY: Shared reference to a live Objective-C object.
unsafe impl Receiver for &AnyObject {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        ptr::from_ref(self).cast_mut()
    }
}

impl sealed::Sealed for &mut AnyObject {}
// SAFETY: Exclusive reference to a live Objective-C object.
unsafe impl Receiver for &mut AnyObject {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        ptr::from_mut(self)
    }
}

impl sealed::Sealed for &Class {}
// SAFETY: Objective-C classes are valid message receivers.
unsafe impl Receiver for &Class {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        ptr::from_ref(self).cast_mut().cast()
    }
}

impl<T> sealed::Sealed for &Retained<T> {}
// SAFETY: `Retained<T>` holds a live owned Objective-C object pointer.
unsafe impl<T> Receiver for &Retained<T> {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self.as_ptr().cast()
    }
}

impl<T> sealed::Sealed for &mut Retained<T> {}
// SAFETY: `Retained<T>` holds a live owned Objective-C object pointer.
unsafe impl<T> Receiver for &mut Retained<T> {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self.as_ptr().cast()
    }
}

impl sealed::Sealed for &NSString {}
// SAFETY: `NSString` is toll-free bridged to a live `CFStringRef`.
unsafe impl Receiver for &NSString {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        self.as_objc_ptr().cast_mut()
    }
}

/// Crate-internal marker for concrete opaque Objective-C object wrappers
/// accepted directly by reference in [`crate::msg_send!`].
///
/// # Safety
///
/// Implementors must represent valid Objective-C object instances (never
/// `AnyObject`, `Class`, `Retained<T>`, or `NSString`) whose pointer is
/// ABI-compatible with `*mut AnyObject`.
#[cfg(any(feature = "foundation", feature = "quartz-core", feature = "metal"))]
pub(crate) unsafe trait ObjcObject: RefType {}

#[cfg(any(feature = "foundation", feature = "quartz-core", feature = "metal"))]
impl<T: ObjcObject> sealed::Sealed for &T {}
#[cfg(any(feature = "foundation", feature = "quartz-core", feature = "metal"))]
// SAFETY: Shared reference to a live concrete Objective-C object wrapper.
unsafe impl<T: ObjcObject> Receiver for &T {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        ptr::from_ref(self).cast_mut().cast()
    }
}

#[cfg(any(feature = "foundation", feature = "quartz-core", feature = "metal"))]
impl<T: ObjcObject> sealed::Sealed for &mut T {}
#[cfg(any(feature = "foundation", feature = "quartz-core", feature = "metal"))]
// SAFETY: Exclusive reference to a live concrete Objective-C object wrapper.
unsafe impl<T: ObjcObject> Receiver for &mut T {
    #[inline]
    fn as_receiver_ptr(self) -> *mut AnyObject {
        ptr::from_mut(self).cast()
    }
}

/// Tuple of arguments forwarded through `objc_msgSend`.
///
/// # Safety
///
/// Implemented only for tuples of 0 to 12 elements. Callers must ensure each
/// element's ABI matches the target Objective-C method.
#[doc(hidden)]
pub unsafe trait MsgArgs: sealed::Sealed {
    /// Invokes `imp` with `(receiver, sel, ...self)` using `"C-unwind"` ABI.
    ///
    /// # Safety
    ///
    /// `imp` must match `Ret`'s return ABI, and `(receiver, sel, self, Ret)`
    /// must match the target method's signature.
    unsafe fn invoke<Ret>(self, imp: Imp, receiver: *mut AnyObject, sel: Sel) -> Ret;
}

macro_rules! impl_msg_args {
    ($($name:ident : $ty:ident),*) => {
        impl<$($ty),*> sealed::Sealed for ($($ty,)*) {}

        // SAFETY: Unpacks the tuple into fixed non-variadic `"C-unwind"`
        // arguments after `(receiver, sel)`, matching Apple's `objc_msgSend` ABI.
        unsafe impl<$($ty),*> MsgArgs for ($($ty,)*) {
            #[inline]
            unsafe fn invoke<Ret>(self, imp: Imp, receiver: *mut AnyObject, sel: Sel) -> Ret {
                let ($($name,)*) = self;
                // SAFETY: Apple's Objective-C runtime requires casting
                // `objc_msgSend` (or `_stret`) to the exact non-variadic
                // signature before calling. Caller ensures ABI compatibility.
                unsafe {
                    let f: unsafe extern "C-unwind" fn(*mut AnyObject, Sel $(, $ty)*) -> Ret =
                        mem::transmute::<
                            Imp,
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel $(, $ty)*) -> Ret,
                        >(imp);
                    f(receiver, sel $(, $name)*)
                }
            }
        }
    };
}

impl_msg_args!();
impl_msg_args!(a0: A0);
impl_msg_args!(a0: A0, a1: A1);
impl_msg_args!(a0: A0, a1: A1, a2: A2);
impl_msg_args!(a0: A0, a1: A1, a2: A2, a3: A3);
impl_msg_args!(a0: A0, a1: A1, a2: A2, a3: A3, a4: A4);
impl_msg_args!(a0: A0, a1: A1, a2: A2, a3: A3, a4: A4, a5: A5);
impl_msg_args!(a0: A0, a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6);
impl_msg_args!(a0: A0, a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7);
impl_msg_args!(a0: A0, a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8);
impl_msg_args!(a0: A0, a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9);
impl_msg_args!(a0: A0, a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10);
impl_msg_args!(a0: A0, a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7, a8: A8, a9: A9, a10: A10, a11: A11);

/// Internal entry point for [`crate::msg_send!`].
///
/// # Safety
///
/// See [`crate::msg_send!`].
#[doc(hidden)]
#[inline]
pub unsafe fn __send_msg<R: Receiver, A: MsgArgs, Ret>(receiver: R, sel: Sel, args: A) -> Ret {
    let imp = msg_send_fn::<Ret>();
    let ptr = receiver.as_receiver_ptr();
    // SAFETY: Caller guarantees receiver, selector, arguments, and return type
    // match the target method; `imp` matches `Ret`'s ABI.
    unsafe { args.invoke(imp, ptr, sel) }
}

/// Internal entry point for [`crate::msg_send_super!`].
///
/// # Safety
///
/// See [`crate::msg_send_super!`].
#[doc(hidden)]
#[inline]
pub unsafe fn __send_msg_super<R: Receiver, A: MsgArgs, Ret>(
    receiver: R,
    super_class: *const Class,
    sel: Sel,
    args: A,
) -> Ret {
    let mut sup = objc_super {
        receiver: receiver.as_receiver_ptr(),
        super_class,
    };
    let imp = msg_send_super_fn::<Ret>();
    let sup_ptr = (&raw mut sup).cast::<AnyObject>();
    // SAFETY: `sup` remains live for the duration of the call; `imp` matches
    // `Ret`'s ABI; caller guarantees method signature compatibility.
    unsafe { args.invoke(imp, sup_ptr, sel) }
}
