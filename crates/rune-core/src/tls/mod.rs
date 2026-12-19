//! Process-wide single-key thread-local storage facade for Android.
//!
//! Android targets (`*-linux-android*`) compile `std::thread_local!` with emulated TLS, allocating
//! one Bionic `pthread_key_t` per static against a hard process-wide limit of 128 keys. On Android,
//! [`thread_local!`] multiplexes every migrated static onto a single `pthread_key_t` owned by
//! [`bank`]. On every other target, it expands straight to `::std::thread_local!` with zero
//! overhead and re-exports `std::thread::{AccessError, LocalKey}` unchanged.

#[cfg(any(target_os = "android", all(test, unix)))]
pub(crate) mod bank;

#[cfg(not(target_os = "android"))]
pub use std::thread::{AccessError, LocalKey};

#[cfg(target_os = "android")]
pub use bank::{AccessError, LocalKey};

#[cfg(not(target_os = "android"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __rune_thread_local {
    ($($tt:tt)*) => {
        ::std::thread_local! { $($tt)* }
    };
}

#[cfg(target_os = "android")]
#[doc(hidden)]
#[macro_export]
macro_rules! __rune_thread_local {
    () => {};

    (
        $(#[$attr:meta])*
        $vis:vis static $name:ident: $t:ty = const $init:block;
        $($rest:tt)*
    ) => {
        $(#[$attr])*
        $vis static $name: $crate::tls::LocalKey<$t> = {
            fn __init() -> $t $init
            $crate::tls::LocalKey::__new(__init)
        };
        $crate::__rune_thread_local! { $($rest)* }
    };

    (
        $(#[$attr:meta])*
        $vis:vis static $name:ident: $t:ty = const $init:block
    ) => {
        $(#[$attr])*
        $vis static $name: $crate::tls::LocalKey<$t> = {
            fn __init() -> $t $init
            $crate::tls::LocalKey::__new(__init)
        };
    };

    (
        $(#[$attr:meta])*
        $vis:vis static $name:ident: $t:ty = $init:expr;
        $($rest:tt)*
    ) => {
        $(#[$attr])*
        $vis static $name: $crate::tls::LocalKey<$t> = {
            #[allow(unused_braces)]
            fn __init() -> $t {
                $init
            }
            $crate::tls::LocalKey::__new(__init)
        };
        $crate::__rune_thread_local! { $($rest)* }
    };

    (
        $(#[$attr:meta])*
        $vis:vis static $name:ident: $t:ty = $init:expr
    ) => {
        $(#[$attr])*
        $vis static $name: $crate::tls::LocalKey<$t> = {
            #[allow(unused_braces)]
            fn __init() -> $t {
                $init
            }
            $crate::tls::LocalKey::__new(__init)
        };
    };
}

#[doc(hidden)]
pub use crate::__rune_thread_local as thread_local;

#[cfg(all(test, unix))]
mod tests;
