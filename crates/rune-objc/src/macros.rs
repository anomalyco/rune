//! Crate-internal macros and pointer helpers shared across optional Apple
//! framework modules.

#![allow(unused_macros, dead_code)]

use core::ptr;

use crate::cf::NSString;
use crate::runtime::{AnyObject, BOOL, Sel, from_objc_bool};

/// Converts an optional shared reference into a nullable raw const pointer.
#[inline]
pub(crate) fn opt_ptr<T>(value: Option<&T>) -> *const T {
    value.map_or(ptr::null(), ptr::from_ref)
}

/// Converts an optional [`NSString`] into a nullable raw `*const AnyObject`.
#[inline]
pub(crate) fn opt_ns_str(value: Option<&NSString>) -> *const AnyObject {
    value.map_or(ptr::null(), NSString::as_objc_ptr)
}

/// Returns `true` if `obj` responds to `selector` (`-[NSObject respondsToSelector:]`).
///
/// # Safety
///
/// `obj` must be a valid, non-null Objective-C object or class pointer.
#[inline]
pub(crate) unsafe fn responds_to(obj: *mut AnyObject, selector: Sel) -> bool {
    // SAFETY: Caller guarantees `obj` is a valid, non-null Objective-C object or class.
    let ok: BOOL = unsafe { crate::msg_send![obj, respondsToSelector: selector] };
    from_objc_bool(ok)
}

/// Defines a concrete, `#[repr(C)]` align-1 zero-sized opaque CoreFoundation
/// wrapper type implementing [`RefType`](crate::RefType).
macro_rules! define_cf_type {
    ($(#[$meta:meta])* $vis:vis struct $name:ident;) => {
        $(#[$meta])*
        #[repr(C)]
        $vis struct $name {
            _priv: [u8; 0],
            _opaque: crate::runtime::Opaque,
        }

        // SAFETY: `$name` is a `#[repr(C)]` align-1 zero-sized opaque CF-bridged
        // object wrapper; any non-null instance pointer is valid to borrow as `&Self`.
        unsafe impl crate::runtime::RefType for $name {}
    };
}

/// Defines a concrete, `#[repr(C)]` align-1 zero-sized opaque Objective-C
/// object wrapper type implementing [`RefType`](crate::RefType) and
/// [`ObjcObject`](crate::runtime::ObjcObject).
macro_rules! define_objc_type {
    ($(#[$meta:meta])* $vis:vis struct $name:ident;) => {
        $(#[$meta])*
        #[repr(C)]
        $vis struct $name {
            _priv: [u8; 0],
            _opaque: crate::runtime::Opaque,
        }

        // SAFETY: `$name` is a `#[repr(C)]` align-1 zero-sized opaque Objective-C
        // object wrapper; any non-null instance pointer is valid to borrow as `&Self`.
        unsafe impl crate::runtime::RefType for $name {}

        // SAFETY: `$name` represents a live Objective-C instance whose pointer
        // is ABI-compatible with `*mut AnyObject` for `objc_msgSend`.
        unsafe impl crate::runtime::ObjcObject for $name {}

        impl $name {
            /// Returns a raw typed mutable pointer to this object.
            #[inline]
            $vis const fn as_ptr(&self) -> *mut Self {
                ::core::ptr::from_ref(self).cast_mut()
            }

            /// Returns this object erased to an Objective-C `*mut AnyObject`.
            #[inline]
            $vis const fn as_objc_ptr(&self) -> *mut crate::runtime::AnyObject {
                ::core::ptr::from_ref(self)
                    .cast_mut()
                    .cast::<crate::runtime::AnyObject>()
            }

            /// Borrows this object as an untyped [`AnyObject`](crate::AnyObject).
            #[inline]
            $vis fn as_any_object(&self) -> &crate::runtime::AnyObject {
                // SAFETY: `$name` and `AnyObject` are both align-1 zero-sized
                // opaque Objective-C wrappers; `self` is a valid instance.
                unsafe { &*::core::ptr::from_ref(self).cast::<crate::runtime::AnyObject>() }
            }
        }
    };
}

/// Implements `Deref<Target = $sup>` for an opaque Objective-C subclass or
/// refined protocol wrapper `$sub`.
macro_rules! impl_objc_deref {
    ($sub:ty => $sup:ty) => {
        impl ::core::ops::Deref for $sub {
            type Target = $sup;

            #[inline]
            fn deref(&self) -> &$sup {
                // SAFETY: `$sub` is an Objective-C subtype of `$sup`, and both
                // are align-1 zero-sized `#[repr(C)]` opaque wrappers.
                unsafe { &*::core::ptr::from_ref(self).cast::<$sup>() }
            }
        }
    };
}

/// Implements `pub fn new() -> Retained<Self>` via `+[Self new]`.
macro_rules! impl_objc_new {
    ($ty:ident) => {
        impl $ty {
            /// Allocates and initializes a new instance via `+[Self new]`.
            #[inline]
            pub fn new() -> crate::Retained<Self> {
                let cls = crate::class!($ty);
                // SAFETY: `$ty` is a loaded Objective-C class responding to
                // `+new`, returning a `+1` owned instance.
                let raw: *mut Self = unsafe { crate::msg_send![cls, new] };
                // SAFETY: `raw` is `+1` retained per the `new` method family.
                unsafe { crate::Retained::from_retained(raw) }.expect(concat!(
                    "+[",
                    stringify!($ty),
                    " new] returned NULL"
                ))
            }
        }
    };
}

/// Defines a `#[repr(transparent)]` open integer enum matching Apple's
/// `NS_ENUM` / `CF_ENUM` ABI without UB on unknown OS-version discriminants.
macro_rules! define_enum {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident($ty:ty) {
            $(
                $(#[$cmeta:meta])*
                const $cname:ident = $val:expr;
            )*
        }
    ) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        $vis struct $name(pub $ty);

        #[allow(non_upper_case_globals)]
        impl $name {
            $(
                $(#[$cmeta])*
                pub const $cname: Self = Self($val);
            )*
        }
    };
}

/// Defines a `#[repr(transparent)]` bitflag newtype matching Apple's
/// `NS_OPTIONS` / `CF_OPTIONS` ABI.
macro_rules! define_bitflags {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident($ty:ty) {
            $(
                $(#[$cmeta:meta])*
                const $cname:ident = $val:expr;
            )*
        }
    ) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
        $vis struct $name(pub $ty);

        #[allow(non_upper_case_globals)]
        impl $name {
            $(
                $(#[$cmeta])*
                pub const $cname: Self = Self($val);
            )*

            /// Returns an empty set of flags.
            #[inline]
            pub const fn empty() -> Self {
                Self(0)
            }

            /// Returns the raw underlying bit pattern.
            #[inline]
            pub const fn bits(self) -> $ty {
                self.0
            }

            /// Constructs flags from raw bits, preserving unknown bits.
            #[inline]
            pub const fn from_bits_retain(bits: $ty) -> Self {
                Self(bits)
            }

            /// Returns `true` if no flags are set.
            #[inline]
            pub const fn is_empty(self) -> bool {
                self.0 == 0
            }

            /// Returns `true` if every bit set in `other` is set in `self`.
            #[inline]
            pub const fn contains(self, other: Self) -> bool {
                (self.0 & other.0) == other.0
            }
        }

        impl ::core::ops::BitOr for $name {
            type Output = Self;

            #[inline]
            fn bitor(self, rhs: Self) -> Self {
                Self(self.0 | rhs.0)
            }
        }

        impl ::core::ops::BitOrAssign for $name {
            #[inline]
            fn bitor_assign(&mut self, rhs: Self) {
                self.0 |= rhs.0;
            }
        }

        impl ::core::ops::BitAnd for $name {
            type Output = Self;

            #[inline]
            fn bitand(self, rhs: Self) -> Self {
                Self(self.0 & rhs.0)
            }
        }

        impl ::core::ops::BitAndAssign for $name {
            #[inline]
            fn bitand_assign(&mut self, rhs: Self) {
                self.0 &= rhs.0;
            }
        }

        impl ::core::ops::BitXor for $name {
            type Output = Self;

            #[inline]
            fn bitxor(self, rhs: Self) -> Self {
                Self(self.0 ^ rhs.0)
            }
        }

        impl ::core::ops::Not for $name {
            type Output = Self;

            #[inline]
            fn not(self) -> Self {
                Self(!self.0)
            }
        }
    };
}
