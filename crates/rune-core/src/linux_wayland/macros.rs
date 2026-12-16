//! Public dispatch helper macros and compact internal code-generation macros.

/// Implements [`Dispatch::event_created_child`] for an interface whose events create child proxies.
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "redox"
    )),
    any(feature = "wayland", feature = "wayland-core")
))]
#[doc(hidden)]
#[macro_export]
macro_rules! event_created_child {
    ($(@< $( $lt:tt $( : $clt:tt $(+ $dlt:tt )* )? ),+ >)? $selftype:ty, $iface:ty, [$($opcode:pat => ($child_iface:ty, $child_udata:expr)),* $(,)?]) => {
        fn event_created_child(
            opcode: u16,
            qhandle: &$crate::linux_wayland::QueueHandle<$selftype>,
        ) -> ::std::sync::Arc<dyn $crate::linux_wayland::backend::ObjectData> {
            match opcode {
                $(
                    $opcode => qhandle.make_data::<$child_iface, _>({ $child_udata }),
                )*
                _ => {
                    panic!(
                        "Missing event_created_child specialization for event opcode {} of {}",
                        opcode,
                        <$iface as $crate::linux_wayland::Proxy>::interface().name,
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
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "redox"
    )),
    any(feature = "wayland", feature = "wayland-core")
))]
#[doc(hidden)]
#[macro_export]
macro_rules! delegate_noop {
    ($(@< $( $lt:tt $( : $clt:tt $(+ $dlt:tt )* )? ),+ >)? $dispatch_from:ty : $interface:ty) => {
        impl$(< $( $lt $( : $clt $(+ $dlt )* )? ),+ >)? $crate::linux_wayland::Dispatch<$interface, ()> for $dispatch_from {
            fn event(
                _: &mut Self,
                _: &$interface,
                _: <$interface as $crate::linux_wayland::Proxy>::Event,
                _: &(),
                _: &$crate::linux_wayland::Connection,
                _: &$crate::linux_wayland::QueueHandle<Self>,
            ) {
                unreachable!();
            }
        }
    };
    ($(@< $( $lt:tt $( : $clt:tt $(+ $dlt:tt )* )? ),+ >)? $dispatch_from:ty : ignore $interface:ty) => {
        impl$(< $( $lt $( : $clt $(+ $dlt )* )? ),+ >)? $crate::linux_wayland::Dispatch<$interface, ()> for $dispatch_from {
            fn event(
                _: &mut Self,
                _: &$interface,
                _: <$interface as $crate::linux_wayland::Proxy>::Event,
                _: &(),
                _: &$crate::linux_wayland::Connection,
                _: &$crate::linux_wayland::QueueHandle<Self>,
            ) {
            }
        }
    };
}

/// Generates a `#[repr(u32)]` Wayland enum with `TryFrom<u32>` and `From<E> for u32`.
macro_rules! wl_enum {
    ($name:ident { $($variant:ident = $val:expr),* $(,)? }) => {
        #[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[non_exhaustive]
        #[repr(u32)]
        pub enum $name {
            $($variant = $val,)*
        }

        impl TryFrom<u32> for $name {
            type Error = ();
            #[inline]
            fn try_from(val: u32) -> Result<Self, ()> {
                match val {
                    $($val => Ok(Self::$variant),)*
                    _ => Err(()),
                }
            }
        }

        impl From<$name> for u32 {
            #[inline]
            fn from(val: $name) -> u32 {
                val as u32
            }
        }
    };
}

/// Generates a zero-dependency `u32` bitfield type matching the `bitflags` surface used by Rune.
macro_rules! wl_bits {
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
            pub const fn from_bits(bits: u32) -> Option<Self> {
                if (bits & !Self::ALL_BITS) == 0 { Some(Self(bits)) } else { None }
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

        impl core::ops::BitOr for $name {
            type Output = Self;
            #[inline]
            fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) }
        }
        impl core::ops::BitOrAssign for $name {
            #[inline]
            fn bitor_assign(&mut self, rhs: Self) { self.0 |= rhs.0; }
        }
        impl core::ops::BitAnd for $name {
            type Output = Self;
            #[inline]
            fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) }
        }
        impl core::ops::BitAndAssign for $name {
            #[inline]
            fn bitand_assign(&mut self, rhs: Self) { self.0 &= rhs.0; }
        }
        impl core::ops::BitXor for $name {
            type Output = Self;
            #[inline]
            fn bitxor(self, rhs: Self) -> Self { Self(self.0 ^ rhs.0) }
        }
        impl core::ops::BitXorAssign for $name {
            #[inline]
            fn bitxor_assign(&mut self, rhs: Self) { self.0 ^= rhs.0; }
        }
        impl core::ops::Sub for $name {
            type Output = Self;
            #[inline]
            fn sub(self, rhs: Self) -> Self { Self(self.0 & !rhs.0) }
        }
        impl core::ops::Not for $name {
            type Output = Self;
            #[inline]
            fn not(self) -> Self { self.complement() }
        }
        impl TryFrom<u32> for $name {
            type Error = ();
            #[inline]
            fn try_from(val: u32) -> Result<Self, ()> { Self::from_bits(val).ok_or(()) }
        }
        impl From<$name> for u32 {
            #[inline]
            fn from(val: $name) -> u32 { val.0 }
        }
    };
}

/// Declares a typed proxy struct backed by `ProxyInner`.
macro_rules! wl_proxy_struct {
    ($name:ident, $desc:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub struct $name {
            pub(crate) inner: $crate::linux_wayland::types::ProxyInner,
        }
        #[allow(unused_variables, unreachable_code)]
        impl $crate::linux_wayland::types::Proxy for $name {
            type Event = Event;
            #[inline]
            fn interface() -> &'static $crate::linux_wayland::types::Interface { &$desc }
            #[inline]
            fn from_inner(inner: $crate::linux_wayland::types::ProxyInner) -> Self {
                if $crate::linux_wayland::types::same_interface(inner.id.interface(), &$desc) {
                    Self { inner }
                } else {
                    Self { inner: $crate::linux_wayland::types::ProxyInner::inert(inner.backend, &$desc) }
                }
            }
            #[inline]
            fn inner(&self) -> &$crate::linux_wayland::types::ProxyInner { &self.inner }
            fn parse_event(
                conn: &$crate::linux_wayland::queue::Connection,
                msg: $crate::linux_wayland::types::RawMessage,
                sender_data: Option<::std::sync::Arc<dyn $crate::linux_wayland::types::ObjectData>>,
            ) -> Result<(Self, Event), $crate::linux_wayland::types::DispatchError> {
                parse_event_impl(conn, msg, sender_data)
            }
        }
    };
}

pub(crate) use {wl_bits, wl_enum, wl_proxy_struct};