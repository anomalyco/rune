//! Zero-dependency `bitflags!` macro compatible with common `bitflags` 2 syntax.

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

                /// Iterates over `(name, flag)` pairs for non-zero named flags
                /// wholly contained in `self` that still overlap the remaining
                /// unyielded bits, in declaration order (matching `bitflags` 2).
                #[inline]
                #[allow(deprecated)]
                pub fn iter_names(
                    &self,
                ) -> impl ::core::iter::Iterator<Item = (&'static str, Self)> + use<> {
                    #[allow(clippy::let_and_return)]
                    const FLAGS: &[::core::option::Option<(&str, $T)>] = &[
                        $(
                            {
                                #[allow(unused_mut)]
                                let mut entry: ::core::option::Option<(&str, $T)> =
                                    ::core::option::Option::None;
                                $crate::bitflags!(
                                    @if_cfg [], [ $( [ $($inner)* ] )* ],
                                    {
                                        entry = ::core::option::Option::Some((
                                            ::core::stringify!($Flag),
                                            $Name::$Flag.0,
                                        ));
                                    }
                                );
                                entry
                            },
                        )*
                    ];
                    let original = self.0;
                    let mut remaining = self.0;
                    ::core::iter::Iterator::filter_map(
                        ::core::iter::Iterator::copied(FLAGS.iter()),
                        move |entry| {
                            let (name, bits) = entry?;
                            if bits != 0 && (original & bits) == bits && (remaining & bits) != 0 {
                                remaining &= !bits;
                                ::core::option::Option::Some((name, Self(bits)))
                            } else {
                                ::core::option::Option::None
                            }
                        },
                    )
                }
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
