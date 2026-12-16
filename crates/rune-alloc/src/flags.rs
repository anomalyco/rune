//! Zero-dependency `bitflags!` macro compatible with common `bitflags` 2 syntax.

/// Primitive integer backing a [`bitflags!`] type.
#[doc(hidden)]
pub trait FlagBits: Copy + Eq + 'static {
    const ZERO: Self;
    fn bit_contains(self, other: Self) -> bool;
    fn bit_intersects(self, other: Self) -> bool;
    fn bit_remove(&mut self, other: Self);
}

macro_rules! impl_flag_bits {
    ($($t:ty),+ $(,)?) => {
        $(
            impl FlagBits for $t {
                const ZERO: Self = 0;
                #[inline] fn bit_contains(self, other: Self) -> bool { (self & other) == other }
                #[inline] fn bit_intersects(self, other: Self) -> bool { (self & other) != 0 }
                #[inline] fn bit_remove(&mut self, other: Self) { *self &= !other; }
            }
        )+
    };
}

impl_flag_bits!(u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize);

/// Internal bridge connecting a [`bitflags!`] wrapper to its backing integer.
#[doc(hidden)]
pub trait BitFlagsSpec: 'static {
    type Bits: FlagBits;
    fn raw_bits(&self) -> Self::Bits;
    fn from_raw_bits(bits: Self::Bits) -> Self;
}

/// Const-compatible UTF-8 byte equality used by generated `from_name` methods.
#[doc(hidden)]
#[inline]
#[must_use]
pub const fn __bitflags_str_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Iterator over contained, defined, named flags in declaration order.
///
/// Matches `bitflags` 2's `IterNames`: yields `(name, flag)` pairs for non-zero
/// named flags wholly contained in the source that still overlap unyielded bits.
/// Remaining (including unknown) bits can be inspected via [`Self::remaining`].
#[derive(Clone, Debug)]
pub struct FlagsIterNames<B: 'static> {
    flags: &'static [Option<(&'static str, B)>],
    idx: usize,
    original: B,
    remaining: B,
}

impl<B: 'static> FlagsIterNames<B> {
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub const fn __new(flags: &'static [Option<(&'static str, B)>], original: B, remaining: B) -> Self {
        Self { flags, idx: 0, original, remaining }
    }

    /// Returns the bits not yet yielded as named flags (matching `bitflags::iter::IterNames::remaining`).
    #[inline]
    #[must_use]
    pub const fn remaining(&self) -> &B { &self.remaining }
}

impl<B: BitFlagsSpec> Iterator for FlagsIterNames<B> {
    type Item = (&'static str, B);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let original = self.original.raw_bits();
        let mut remaining = self.remaining.raw_bits();
        while let Some(entry) = self.flags.get(self.idx) {
            if remaining == B::Bits::ZERO {
                return None;
            }
            self.idx += 1;
            let Some((name, flag)) = entry else {
                continue;
            };
            let bits = flag.raw_bits();
            if bits != B::Bits::ZERO
                && original.bit_contains(bits)
                && remaining.bit_intersects(bits)
            {
                remaining.bit_remove(bits);
                self.remaining = B::from_raw_bits(remaining);
                return Some((*name, B::from_raw_bits(bits)));
            }
        }
        None
    }
}

/// Iterator over contained flag values produced by `iter` and `IntoIterator`.
///
/// Matches `bitflags` 2's `Iter`: yields each contained named flag value first,
/// then yields any remaining unknown bits together as a single final value so
/// `into_iter().collect()` round-trips losslessly.
#[derive(Clone, Debug)]
pub struct FlagsIter<B: 'static> {
    inner: FlagsIterNames<B>,
    done: bool,
}

impl<B: 'static> FlagsIter<B> {
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub const fn __new(flags: &'static [Option<(&'static str, B)>], original: B, remaining: B) -> Self {
        Self { inner: FlagsIterNames::__new(flags, original, remaining), done: false }
    }
}

impl<B: BitFlagsSpec> Iterator for FlagsIter<B> {
    type Item = B;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if let Some((_, flag)) = self.inner.next() {
            return Some(flag);
        }
        if !self.done {
            self.done = true;
            let rem = self.inner.remaining.raw_bits();
            if rem != B::Bits::ZERO {
                return Some(B::from_raw_bits(rem));
            }
        }
        None
    }
}

/// Defines one or more strongly typed bitmask structs wrapping an integer type.
///
/// Matches the common `bitflags` 2 syntax: outer attributes such as
/// `#[repr(transparent)]` and
/// `#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]` are forwarded
/// directly to the generated struct, so callers can omit `Default` when
/// providing a custom `impl Default`.
///
/// # Example
///
/// ```
/// rune_alloc::bitflags! {
///     #[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
///     pub struct Access: u8 {
///         const READ = 1 << 0;
///         const WRITE = 1 << 1;
///         const EXEC = 1 << 2;
///     }
/// }
///
/// let rw = Access::READ | Access::WRITE;
/// assert!(rw.contains(Access::READ));
/// assert!(!rw.intersects(Access::EXEC));
/// ```
#[macro_export]
macro_rules! bitflags {
    (@if_cfg [$($cfgs:tt)*], [ [cfg($($cfg:tt)*)] $($rest:tt)* ], { $($body:tt)* }) => {
        $crate::bitflags!(@if_cfg [$($cfgs)* #[cfg($($cfg)*)]], [ $($rest)* ], { $($body)* });
    };
    (@if_cfg [$($cfgs:tt)*], [ [$($other:tt)*] $($rest:tt)* ], { $($body:tt)* }) => {
        $crate::bitflags!(@if_cfg [$($cfgs)*], [ $($rest)* ], { $($body)* });
    };
    (@if_cfg [$($cfgs:tt)*], [], { $($body:tt)* }) => {
        $($cfgs)*
        { $($body)* }
    };
    (
        $(
            $(#[$outer:meta])*
            $vis:vis struct $Name:ident : $T:ty {
                $(
                    $(#[$($inner:tt)*])*
                    const $Flag:ident = $value:expr;
                )*
            }
        )*
    ) => {
        $(
            $(#[$outer])*
            $vis struct $Name($T);

            #[allow(dead_code)]
            impl $Name {
                $(
                    $(#[$($inner)*])*
                    pub const $Flag: Self = Self($value);
                )*

                /// Returns an empty set of flags.
                #[inline]
                #[must_use]
                pub const fn empty() -> Self {
                    Self(0)
                }

                /// Returns the set containing all defined flags.
                #[inline]
                #[must_use]
                #[allow(unused_mut, deprecated)]
                pub const fn all() -> Self {
                    let mut bits: $T = 0;
                    $(
                        $crate::bitflags!(
                            @if_cfg [], [ $( [ $($inner)* ] )* ],
                            { bits |= Self::$Flag.0; }
                        );
                    )*
                    Self(bits)
                }

                /// Returns the raw underlying bit pattern.
                #[inline]
                #[must_use]
                pub const fn bits(&self) -> $T {
                    self.0
                }

                /// Converts from raw bits unless any unknown bits are set.
                #[inline]
                #[must_use]
                pub const fn from_bits(bits: $T) -> ::core::option::Option<Self> {
                    if (bits & Self::all().0) == bits {
                        ::core::option::Option::Some(Self(bits))
                    } else {
                        ::core::option::Option::None
                    }
                }

                /// Converts from raw bits, clearing any bits outside [`Self::all`].
                #[inline]
                #[must_use]
                pub const fn from_bits_truncate(bits: $T) -> Self {
                    Self(bits & Self::all().0)
                }

                /// Converts from raw bits without clearing unknown bits.
                #[inline]
                #[must_use]
                pub const fn from_bits_retain(bits: $T) -> Self {
                    Self(bits)
                }

                /// Returns `true` if no bits are currently set.
                #[inline]
                #[must_use]
                pub const fn is_empty(&self) -> bool {
                    self.0 == 0
                }

                /// Returns `true` if every bit in [`Self::all`] is set.
                #[inline]
                #[must_use]
                pub const fn is_all(&self) -> bool {
                    let all = Self::all().0;
                    (self.0 & all) == all
                }

                /// Returns `true` if any bit outside [`Self::all`] is set.
                #[inline]
                #[must_use]
                pub const fn contains_unknown_bits(&self) -> bool {
                    (self.0 & !Self::all().0) != 0
                }

                /// Returns `true` if all bits in `other` are set in `self`.
                #[inline]
                #[must_use]
                pub const fn contains(&self, other: Self) -> bool {
                    (self.0 & other.0) == other.0
                }

                /// Returns `true` if any bit in `other` is set in `self`.
                #[inline]
                #[must_use]
                pub const fn intersects(&self, other: Self) -> bool {
                    (self.0 & other.0) != 0
                }

                /// Inserts all bits in `other` into `self`.
                #[inline]
                pub fn insert(&mut self, other: Self) {
                    self.0 |= other.0;
                }

                /// Removes all bits in `other` from `self`.
                #[inline]
                pub fn remove(&mut self, other: Self) {
                    self.0 &= !other.0;
                }

                /// Toggles all bits in `other` within `self`.
                #[inline]
                pub fn toggle(&mut self, other: Self) {
                    self.0 ^= other.0;
                }

                /// Inserts `other` when `value` is `true`, or removes it when `false`.
                #[inline]
                pub fn set(&mut self, other: Self, value: bool) {
                    if value {
                        self.insert(other);
                    } else {
                        self.remove(other);
                    }
                }

                /// Clears all bits.
                #[inline]
                pub fn clear(&mut self) {
                    self.0 = 0;
                }

                /// Clears any bits not present in [`Self::all`].
                #[inline]
                pub fn truncate(&mut self) {
                    self.0 &= Self::all().0;
                }

                /// Returns the bitwise union (`self | other`).
                #[inline]
                #[must_use]
                pub const fn union(self, other: Self) -> Self {
                    Self(self.0 | other.0)
                }

                /// Returns the bitwise intersection (`self & other`).
                #[inline]
                #[must_use]
                pub const fn intersection(self, other: Self) -> Self {
                    Self(self.0 & other.0)
                }

                /// Returns the bitwise difference (`self & !other`).
                #[inline]
                #[must_use]
                pub const fn difference(self, other: Self) -> Self {
                    Self(self.0 & !other.0)
                }

                /// Returns the bitwise symmetric difference (`self ^ other`).
                #[inline]
                #[must_use]
                pub const fn symmetric_difference(self, other: Self) -> Self {
                    Self(self.0 ^ other.0)
                }

                /// Returns the bitwise complement truncated to [`Self::all`].
                #[inline]
                #[must_use]
                pub const fn complement(self) -> Self {
                    Self(!self.0 & Self::all().0)
                }

                #[allow(clippy::let_and_return, deprecated)]
                const __FLAGS: &[::core::option::Option<(&str, Self)>] = &[
                    $(
                        {
                            #[allow(unused_mut)]
                            let mut entry: ::core::option::Option<(&str, Self)> =
                                ::core::option::Option::None;
                            $crate::bitflags!(
                                @if_cfg [], [ $( [ $($inner)* ] )* ],
                                {
                                    entry = ::core::option::Option::Some((
                                        ::core::stringify!($Flag),
                                        Self::$Flag,
                                    ));
                                }
                            );
                            entry
                        },
                    )*
                ];

                /// Returns the flag matching `name`, or `None` if `name` is
                /// empty or does not match any active defined flag.
                #[inline]
                #[must_use]
                pub const fn from_name(name: &str) -> ::core::option::Option<Self> {
                    if name.is_empty() {
                        return ::core::option::Option::None;
                    }
                    let mut i = 0;
                    while i < Self::__FLAGS.len() {
                        if let ::core::option::Option::Some((flag_name, flag)) = &Self::__FLAGS[i] {
                            if $crate::__bitflags_str_eq(*flag_name, name) {
                                return ::core::option::Option::Some(Self(flag.0));
                            }
                        }
                        i += 1;
                    }
                    ::core::option::Option::None
                }

                /// Iterates over contained named flag values in declaration
                /// order, yielding any remaining unknown bits as one final
                /// value (matching `bitflags` 2).
                #[inline]
                #[must_use]
                pub const fn iter(&self) -> $crate::FlagsIter<Self> {
                    $crate::FlagsIter::__new(Self::__FLAGS, Self(self.0), Self(self.0))
                }

                /// Iterates over `(name, flag)` pairs for non-zero named flags
                /// wholly contained in `self` that still overlap the remaining
                /// unyielded bits, in declaration order (matching `bitflags` 2).
                #[inline]
                #[must_use]
                pub const fn iter_names(&self) -> $crate::FlagsIterNames<Self> {
                    $crate::FlagsIterNames::__new(Self::__FLAGS, Self(self.0), Self(self.0))
                }
            }

            impl $crate::BitFlagsSpec for $Name {
                type Bits = $T;

                #[inline]
                fn raw_bits(&self) -> $T {
                    self.0
                }

                #[inline]
                fn from_raw_bits(bits: $T) -> Self {
                    Self(bits)
                }
            }

            impl ::core::iter::IntoIterator for $Name {
                type Item = Self;
                type IntoIter = $crate::FlagsIter<Self>;

                #[inline]
                fn into_iter(self) -> Self::IntoIter {
                    self.iter()
                }
            }

            impl ::core::fmt::Binary for $Name {
                #[inline] fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result { ::core::fmt::Binary::fmt(&self.0, f) }
            }
            impl ::core::fmt::Octal for $Name {
                #[inline] fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result { ::core::fmt::Octal::fmt(&self.0, f) }
            }
            impl ::core::fmt::LowerHex for $Name {
                #[inline] fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result { ::core::fmt::LowerHex::fmt(&self.0, f) }
            }
            impl ::core::fmt::UpperHex for $Name {
                #[inline] fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result { ::core::fmt::UpperHex::fmt(&self.0, f) }
            }

            impl ::core::ops::BitOr for $Name {
                type Output = Self;

                #[inline]
                fn bitor(self, rhs: Self) -> Self {
                    Self(self.0 | rhs.0)
                }
            }

            impl ::core::ops::BitOrAssign for $Name {
                #[inline]
                fn bitor_assign(&mut self, rhs: Self) {
                    self.0 |= rhs.0;
                }
            }

            impl ::core::ops::BitAnd for $Name {
                type Output = Self;

                #[inline]
                fn bitand(self, rhs: Self) -> Self {
                    Self(self.0 & rhs.0)
                }
            }

            impl ::core::ops::BitAndAssign for $Name {
                #[inline]
                fn bitand_assign(&mut self, rhs: Self) {
                    self.0 &= rhs.0;
                }
            }

            impl ::core::ops::BitXor for $Name {
                type Output = Self;

                #[inline]
                fn bitxor(self, rhs: Self) -> Self {
                    Self(self.0 ^ rhs.0)
                }
            }

            impl ::core::ops::BitXorAssign for $Name {
                #[inline]
                fn bitxor_assign(&mut self, rhs: Self) {
                    self.0 ^= rhs.0;
                }
            }

            impl ::core::ops::Sub for $Name {
                type Output = Self;

                #[inline]
                #[allow(clippy::suspicious_arithmetic_impl)]
                fn sub(self, rhs: Self) -> Self {
                    self.difference(rhs)
                }
            }

            impl ::core::ops::SubAssign for $Name {
                #[inline]
                #[allow(clippy::suspicious_op_assign_impl)]
                fn sub_assign(&mut self, rhs: Self) {
                    self.remove(rhs);
                }
            }

            impl ::core::ops::Not for $Name {
                type Output = Self;

                #[inline]
                fn not(self) -> Self {
                    self.complement()
                }
            }

            impl ::core::iter::Extend<Self> for $Name {
                #[inline]
                fn extend<I: ::core::iter::IntoIterator<Item = Self>>(&mut self, iter: I) {
                    for item in iter {
                        self.insert(item);
                    }
                }
            }

            impl ::core::iter::FromIterator<Self> for $Name {
                #[inline]
                fn from_iter<I: ::core::iter::IntoIterator<Item = Self>>(iter: I) -> Self {
                    let mut result = Self::empty();
                    ::core::iter::Extend::extend(&mut result, iter);
                    result
                }
            }
        )*
    };
}
