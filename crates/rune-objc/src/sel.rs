//! Cached Objective-C selector ([`crate::sel!`]) and class ([`crate::class!`])
//! lookup backed by [`std::sync::OnceLock`] and compile-time NUL-terminated
//! [`core::ffi::CStr`] literals.

use core::ffi::CStr;

use crate::runtime::{Class, Sel, objc_getClass, sel_registerName};

#[cold]
#[inline(never)]
fn missing_sel(name: &CStr) -> ! {
    panic!("sel_registerName returned NULL for {name:?}");
}

#[cold]
#[inline(never)]
fn missing_class(name: &CStr) -> ! {
    panic!("Objective-C class {name:?} is not loaded");
}

/// Registers (or retrieves) the interned Objective-C selector for `name`.
#[inline]
pub fn register_sel(name: &CStr) -> Sel {
    // SAFETY: `name` is a valid, NUL-terminated C string.
    unsafe { sel_registerName(name.as_ptr()) }.unwrap_or_else(|| missing_sel(name))
}

/// Looks up a loaded Objective-C class by NUL-terminated name without caching.
#[inline]
pub fn lookup_class(name: &CStr) -> Option<&'static Class> {
    // SAFETY: `name` is a valid, NUL-terminated C string.
    let cls = unsafe { objc_getClass(name.as_ptr()) };
    // SAFETY: Non-null pointers returned by `objc_getClass` refer to loaded,
    // process-global Objective-C class descriptors valid for `'static`.
    unsafe { cls.as_ref() }
}

/// Looks up a loaded Objective-C class by name, panicking if it is not loaded.
#[doc(hidden)]
#[inline]
pub fn require_class(name: &CStr) -> &'static Class {
    lookup_class(name).unwrap_or_else(|| missing_class(name))
}

/// Registers and caches an Objective-C selector using a [`std::sync::OnceLock`]
/// and a compile-time NUL-terminated [`core::ffi::CStr`] (zero heap allocation
/// and no `unsafe` emitted at the call site).
///
/// Accepts unary (`sel!(alloc)`) and keyword (`sel!(initWithBytes:length:encoding:)`)
/// selectors.
#[macro_export]
macro_rules! sel {
    ($name:ident) => {{
        const NAME: &::core::ffi::CStr = match ::core::ffi::CStr::from_bytes_with_nul(
            ::core::concat!(::core::stringify!($name), "\0").as_bytes(),
        ) {
            ::core::result::Result::Ok(s) => s,
            ::core::result::Result::Err(_) => {
                ::core::panic!("Objective-C selector contains an interior NUL byte")
            }
        };
        static CACHE: ::std::sync::OnceLock<$crate::Sel> = ::std::sync::OnceLock::new();
        *CACHE.get_or_init(|| $crate::sel::register_sel(NAME))
    }};
    ($($name:ident :)+) => {{
        const NAME: &::core::ffi::CStr = match ::core::ffi::CStr::from_bytes_with_nul(
            ::core::concat!($(::core::stringify!($name), ":",)+ "\0").as_bytes(),
        ) {
            ::core::result::Result::Ok(s) => s,
            ::core::result::Result::Err(_) => {
                ::core::panic!("Objective-C selector contains an interior NUL byte")
            }
        };
        static CACHE: ::std::sync::OnceLock<$crate::Sel> = ::std::sync::OnceLock::new();
        *CACHE.get_or_init(|| $crate::sel::register_sel(NAME))
    }};
}

/// Looks up and caches an Objective-C [`Class`](crate::Class) using a
/// [`std::sync::OnceLock`] and a compile-time NUL-terminated
/// [`core::ffi::CStr`].
///
/// Panics if the class is not loaded in the current process.
#[macro_export]
macro_rules! class {
    ($name:ident) => {{
        const NAME: &::core::ffi::CStr = match ::core::ffi::CStr::from_bytes_with_nul(
            ::core::concat!(::core::stringify!($name), "\0").as_bytes(),
        ) {
            ::core::result::Result::Ok(s) => s,
            ::core::result::Result::Err(_) => {
                ::core::panic!("Objective-C class name contains an interior NUL byte")
            }
        };
        static CACHE: ::std::sync::OnceLock<&'static $crate::Class> =
            ::std::sync::OnceLock::new();
        *CACHE.get_or_init(|| $crate::sel::require_class(NAME))
    }};
}
