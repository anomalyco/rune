//! Self-contained IEEE 754-2008 binary16 (`f16`) floating-point type for Naga.
//!
//! Replaces the external `half` crate (and its `zerocopy` / `zerocopy-derive` / duplicate `syn`
//! build graph) while preserving exact IEEE-754 round-to-nearest-even conversions, NaN quieting
//! and payload preservation, exact single-rounding decimal `FromStr`, formatting (`Display` /
//! `Debug` / `LowerExp` / `UpperExp`), arithmetic operators, and `num_traits` implementations in
//! `#![no_std]`.

mod convert;
mod traits;

#[cfg(test)]
mod tests;

use core::num::FpCategory;

/// IEEE 754-2008 binary16 ("half precision") floating-point number.
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Default)]
#[repr(transparent)]
#[cfg_attr(feature = "serialize", derive(serde::Serialize))]
#[cfg_attr(feature = "deserialize", derive(serde::Deserialize))]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
pub struct f16(u16);

impl f16 {
    /// Positive zero (`+0.0`).
    pub const ZERO: Self = Self(0x0000);
    /// Negative zero (`-0.0`).
    pub const NEG_ZERO: Self = Self(0x8000);
    /// Multiplicative identity (`1.0`).
    pub const ONE: Self = Self(0x3C00);
    /// Negative one (`-1.0`).
    pub const NEG_ONE: Self = Self(0xBC00);
    /// Smallest finite `f16` value (`-65504.0`).
    pub const MIN: Self = Self(0xFBFF);
    /// Largest finite `f16` value (`65504.0`).
    pub const MAX: Self = Self(0x7BFF);
    /// Smallest positive normal `f16` value (`2^-14`).
    pub const MIN_POSITIVE: Self = Self(0x0400);
    /// Machine epsilon (`2^-10`), difference between `1.0` and the next representable `f16`.
    pub const EPSILON: Self = Self(0x1400);
    /// Positive infinity (`+inf`).
    pub const INFINITY: Self = Self(0x7C00);
    /// Negative infinity (`-inf`).
    pub const NEG_INFINITY: Self = Self(0xFC00);
    /// Canonical quiet NaN.
    pub const NAN: Self = Self(0x7E00);

    /// Constructs an `f16` from its raw IEEE-754 binary16 bit representation.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    /// Returns the raw IEEE-754 binary16 bit representation.
    #[inline]
    #[must_use]
    pub const fn to_bits(self) -> u16 {
        self.0
    }

    /// Creates an `f16` from its little-endian byte representation.
    #[inline]
    #[must_use]
    pub const fn from_le_bytes(bytes: [u8; 2]) -> Self {
        Self(u16::from_le_bytes(bytes))
    }

    /// Returns the little-endian byte representation.
    #[inline]
    #[must_use]
    pub const fn to_le_bytes(self) -> [u8; 2] {
        self.0.to_le_bytes()
    }

    /// Creates an `f16` from its big-endian byte representation.
    #[inline]
    #[must_use]
    pub const fn from_be_bytes(bytes: [u8; 2]) -> Self {
        Self(u16::from_be_bytes(bytes))
    }

    /// Returns the big-endian byte representation.
    #[inline]
    #[must_use]
    pub const fn to_be_bytes(self) -> [u8; 2] {
        self.0.to_be_bytes()
    }

    /// Creates an `f16` from its native-endian byte representation.
    #[inline]
    #[must_use]
    pub const fn from_ne_bytes(bytes: [u8; 2]) -> Self {
        Self(u16::from_ne_bytes(bytes))
    }

    /// Returns the native-endian byte representation.
    #[inline]
    #[must_use]
    pub const fn to_ne_bytes(self) -> [u8; 2] {
        self.0.to_ne_bytes()
    }

    /// Returns `true` if this value is NaN.
    #[inline]
    #[must_use]
    pub const fn is_nan(self) -> bool {
        (self.0 & 0x7FFF) > 0x7C00
    }

    /// Returns `true` if this value is positive or negative infinity.
    #[inline]
    #[must_use]
    pub const fn is_infinite(self) -> bool {
        (self.0 & 0x7FFF) == 0x7C00
    }

    /// Returns `true` if this value is neither infinite nor NaN.
    #[inline]
    #[must_use]
    pub const fn is_finite(self) -> bool {
        (self.0 & 0x7C00) != 0x7C00
    }

    /// Returns `true` if this value is neither zero, subnormal, infinite, nor NaN.
    #[inline]
    #[must_use]
    pub const fn is_normal(self) -> bool {
        let exp = self.0 & 0x7C00;
        exp != 0 && exp != 0x7C00
    }

    /// Returns `true` if this value is subnormal.
    #[inline]
    #[must_use]
    pub const fn is_subnormal(self) -> bool {
        (self.0 & 0x7C00) == 0 && (self.0 & 0x03FF) != 0
    }

    /// Returns `true` if the sign bit is clear (`+0.0`, positive numbers, `+inf`, positive NaN).
    #[inline]
    #[must_use]
    pub const fn is_sign_positive(self) -> bool {
        (self.0 & 0x8000) == 0
    }

    /// Returns `true` if the sign bit is set (`-0.0`, negative numbers, `-inf`, negative NaN).
    #[inline]
    #[must_use]
    pub const fn is_sign_negative(self) -> bool {
        (self.0 & 0x8000) != 0
    }

    /// Returns the IEEE-754 floating-point category of this value.
    #[inline]
    #[must_use]
    pub const fn classify(self) -> FpCategory {
        let exp = self.0 & 0x7C00;
        let mant = self.0 & 0x03FF;
        if exp == 0 {
            if mant == 0 {
                FpCategory::Zero
            } else {
                FpCategory::Subnormal
            }
        } else if exp == 0x7C00 {
            if mant == 0 {
                FpCategory::Infinite
            } else {
                FpCategory::Nan
            }
        } else {
            FpCategory::Normal
        }
    }

    /// Returns the absolute value of `self`.
    #[inline]
    #[must_use]
    pub const fn abs(self) -> Self {
        Self(self.0 & 0x7FFF)
    }

    /// Returns a number composed of the magnitude of `self` and the sign of `sign`.
    #[inline]
    #[must_use]
    pub const fn copysign(self, sign: Self) -> Self {
        Self((self.0 & 0x7FFF) | (sign.0 & 0x8000))
    }

    /// Returns a number representing the sign of `self`.
    #[inline]
    #[must_use]
    pub const fn signum(self) -> Self {
        if self.is_nan() {
            Self::NAN
        } else if self.is_sign_negative() {
            Self::NEG_ONE
        } else {
            Self::ONE
        }
    }

    /// Returns the minimum of `self` and `other`, ignoring NaN if the other operand is non-NaN.
    #[inline]
    #[must_use]
    pub const fn min(self, other: Self) -> Self {
        Self::from_f32(self.to_f32().min(other.to_f32()))
    }

    /// Returns the maximum of `self` and `other`, ignoring NaN if the other operand is non-NaN.
    #[inline]
    #[must_use]
    pub const fn max(self, other: Self) -> Self {
        Self::from_f32(self.to_f32().max(other.to_f32()))
    }

    /// Restricts `self` to the interval `[min, max]`.
    #[inline]
    #[must_use]
    pub const fn clamp(self, min: Self, max: Self) -> Self {
        Self::from_f32(self.to_f32().clamp(min.to_f32(), max.to_f32()))
    }
}
