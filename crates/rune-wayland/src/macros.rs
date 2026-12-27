//! Public dispatch helper macros and compact internal code-generation macros.

/// Implements [`Dispatch::event_created_child`] for an interface whose events create child proxies.
#[cfg(all(
    unix,
    not(any(
        target_vendor = "apple",
        target_os = "android",
        target_os = "redox",
        target_family = "wasm"
    )),
    any(feature = "wayland", feature = "wayland-core")
))]
#[doc(hidden)]
#[macro_export]
macro_rules! event_created_child {
    ($(@< $( $lt:tt $( : $clt:tt $(+ $dlt:tt )* )? ),+ >)? $selftype:ty, $iface:ty, [$($opcode:pat => ($child_iface:ty, $child_udata:expr)),* $(,)?]) => {
        fn event_created_child(
            opcode: u16,
            qhandle: &$crate::QueueHandle<$selftype>,
        ) -> ::std::sync::Arc<dyn $crate::backend::ObjectData> {
            match opcode {
                $(
                    $opcode => qhandle.make_data::<$child_iface, _>({ $child_udata }),
                )*
                _ => {
                    panic!(
                        "Missing event_created_child specialization for event opcode {} of {}",
                        opcode,
                        <$iface as $crate::Proxy>::interface().name,
                    );
                }
            }
        }
    };
}

/// Implements a no-op [`Dispatch`] for an interface with `()` user data.
#[cfg(all(
    unix,
    not(any(
        target_vendor = "apple",
        target_os = "android",
        target_os = "redox",
        target_family = "wasm"
    )),
    any(feature = "wayland", feature = "wayland-core")
))]
#[doc(hidden)]
#[macro_export]
macro_rules! delegate_noop {
    ($(@< $( $lt:tt $( : $clt:tt $(+ $dlt:tt )* )? ),+ >)? $dispatch_from:ty : $interface:ty) => {
        impl$(< $( $lt $( : $clt $(+ $dlt )* )? ),+ >)? $crate::Dispatch<$interface, ()> for $dispatch_from {
            fn event(
                _: &mut Self,
                _: &$interface,
                _: <$interface as $crate::Proxy>::Event,
                _: &(),
                _: &$crate::Connection,
                _: &$crate::QueueHandle<Self>,
            ) {
                unreachable!();
            }
        }
    };
    ($(@< $( $lt:tt $( : $clt:tt $(+ $dlt:tt )* )? ),+ >)? $dispatch_from:ty : ignore $interface:ty) => {
        impl$(< $( $lt $( : $clt $(+ $dlt )* )? ),+ >)? $crate::Dispatch<$interface, ()> for $dispatch_from {
            fn event(
                _: &mut Self,
                _: &$interface,
                _: <$interface as $crate::Proxy>::Event,
                _: &(),
                _: &$crate::Connection,
                _: &$crate::QueueHandle<Self>,
            ) {
            }
        }
    };
}

/// Generates a `#[repr(u32)]` Wayland enum with `TryFrom<u32>` and `From<E> for u32`.
#[doc(hidden)]
#[macro_export]
macro_rules! __wl_enum {
    ($name:ident { $($variant:ident = $val:expr),* $(,)? }) => {
        #[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[non_exhaustive]
        #[repr(u32)]
        pub enum $name {
            $($variant = $val,)*
        }

        impl ::core::convert::TryFrom<u32> for $name {
            type Error = ();
            #[inline]
            fn try_from(val: u32) -> ::core::result::Result<Self, ()> {
                match val {
                    $($val => ::core::result::Result::Ok(Self::$variant),)*
                    _ => ::core::result::Result::Err(()),
                }
            }
        }

        impl ::core::convert::From<$name> for u32 {
            #[inline]
            fn from(val: $name) -> u32 {
                val as u32
            }
        }
    };
}

/// Generates a zero-dependency `u32` bitfield type matching the `bitflags` surface used by Rune.
#[doc(hidden)]
#[macro_export]
macro_rules! __wl_bits {
    ($name:ident { $($flag:ident = $val:expr),* $(,)? }) => {
        #[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
        #[repr(transparent)]
        pub struct $name(u32);

        #[allow(non_upper_case_globals, dead_code)]
        impl $name {
            $(pub const $flag: Self = Self($val);)*
            const ALL_BITS: u32 = 0u32 $(| $val)*;

            #[inline]
            pub const fn empty() -> Self { Self(0) }
            #[inline]
            pub const fn all() -> Self { Self(Self::ALL_BITS) }
            #[inline]
            pub const fn bits(self) -> u32 { self.0 }
            #[inline]
            pub const fn from_bits(bits: u32) -> ::core::option::Option<Self> {
                if (bits & !Self::ALL_BITS) == 0 {
                    ::core::option::Option::Some(Self(bits))
                } else {
                    ::core::option::Option::None
                }
            }
            #[inline]
            pub const fn from_bits_truncate(bits: u32) -> Self { Self(bits & Self::ALL_BITS) }
            #[inline]
            pub const fn from_bits_retain(bits: u32) -> Self { Self(bits) }
            #[inline]
            pub const fn is_empty(self) -> bool { self.0 == 0 }
            #[inline]
            pub const fn contains(self, other: Self) -> bool { (self.0 & other.0) == other.0 }
            #[inline]
            pub const fn intersects(self, other: Self) -> bool { (self.0 & other.0) != 0 }
            #[inline]
            pub fn insert(&mut self, other: Self) { self.0 |= other.0; }
            #[inline]
            pub fn remove(&mut self, other: Self) { self.0 &= !other.0; }
            #[inline]
            pub fn set(&mut self, other: Self, value: bool) {
                if value { self.0 |= other.0; } else { self.0 &= !other.0; }
            }
            #[inline]
            pub const fn union(self, other: Self) -> Self { Self(self.0 | other.0) }
            #[inline]
            pub const fn intersection(self, other: Self) -> Self { Self(self.0 & other.0) }
            #[inline]
            pub const fn difference(self, other: Self) -> Self { Self(self.0 & !other.0) }
            #[inline]
            pub const fn complement(self) -> Self { Self(!self.0 & Self::ALL_BITS) }
        }

        impl ::core::ops::BitOr for $name {
            type Output = Self;
            #[inline]
            fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) }
        }
        impl ::core::ops::BitOrAssign for $name {
            #[inline]
            fn bitor_assign(&mut self, rhs: Self) { self.0 |= rhs.0; }
        }
        impl ::core::ops::BitAnd for $name {
            type Output = Self;
            #[inline]
            fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) }
        }
        impl ::core::ops::BitAndAssign for $name {
            #[inline]
            fn bitand_assign(&mut self, rhs: Self) { self.0 &= rhs.0; }
        }
        impl ::core::ops::BitXor for $name {
            type Output = Self;
            #[inline]
            fn bitxor(self, rhs: Self) -> Self { Self(self.0 ^ rhs.0) }
        }
        impl ::core::ops::BitXorAssign for $name {
            #[inline]
            fn bitxor_assign(&mut self, rhs: Self) { self.0 ^= rhs.0; }
        }
        impl ::core::ops::Sub for $name {
            type Output = Self;
            #[inline]
            fn sub(self, rhs: Self) -> Self { Self(self.0 & !rhs.0) }
        }
        impl ::core::ops::Not for $name {
            type Output = Self;
            #[inline]
            fn not(self) -> Self { self.complement() }
        }
        impl ::core::convert::TryFrom<u32> for $name {
            type Error = ();
            #[inline]
            fn try_from(val: u32) -> ::core::result::Result<Self, ()> {
                Self::from_bits(val).ok_or(())
            }
        }
        impl ::core::convert::From<$name> for u32 {
            #[inline]
            fn from(val: $name) -> u32 { val.0 }
        }
    };
}

/// Declares a typed proxy struct backed by `ProxyInner`.
#[doc(hidden)]
#[macro_export]
macro_rules! __wl_proxy_struct {
    ($name:ident, $desc:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub struct $name {
            pub(crate) inner: $crate::__bindings::ProxyInner,
        }
        #[allow(unused_variables, unreachable_code)]
        impl $crate::__bindings::Proxy for $name {
            type Event = Event;
            #[inline]
            fn interface() -> &'static $crate::__bindings::Interface { &$desc }
            #[inline]
            fn from_inner(inner: $crate::__bindings::ProxyInner) -> Self {
                Self {
                    inner: $crate::__bindings::check_proxy_inner(inner, &$desc),
                }
            }
            #[inline]
            fn inner(&self) -> &$crate::__bindings::ProxyInner { &self.inner }
            fn parse_event(
                conn: &$crate::__bindings::Connection,
                msg: $crate::__bindings::RawMessage,
                sender_data: ::core::option::Option<
                    ::std::sync::Arc<dyn $crate::__bindings::ObjectData>,
                >,
            ) -> ::core::result::Result<(Self, Event), $crate::__bindings::DispatchError> {
                parse_event_impl(conn, msg, sender_data)
            }
        }
    };
}

pub(crate) use crate::{
    __wl_bits as wl_bits, __wl_enum as wl_enum, __wl_proxy_struct as wl_proxy_struct,
};