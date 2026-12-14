//! Self-contained IEEE 754-2008 binary16 (`f16`) floating-point type for Naga.
//!
//! Replaces the external `half` crate (and its `zerocopy` / `zerocopy-derive` / duplicate `syn`
//! build graph) while preserving exact IEEE-754 round-to-nearest-even conversions, NaN payload
//! preservation, formatting (`Display` / `Debug` / `LowerExp` / `UpperExp`), `FromStr`,
//! arithmetic operators, and `num_traits` implementations in `#![no_std]`.

use core::{
    cmp::Ordering,
    fmt,
    iter::{Product, Sum},
    num::{FpCategory, ParseFloatError},
    ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Rem, RemAssign, Sub, SubAssign},
    str::FromStr,
};

use num_traits::{
    float::{Float, FloatConst, FloatCore},
    Bounded, FromPrimitive, Num, NumCast, One, Signed, ToPrimitive, Zero,
};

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

    /// Converts an `f32` to `f16` using IEEE-754 round-to-nearest-even semantics.
    #[inline]
    #[must_use]
    pub const fn from_f32_const(value: f32) -> Self {
        let bits = value.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xFF) as i32;
        let mant = bits & 0x007F_FFFF;

        if exp == 255 {
            if mant == 0 {
                return Self(sign | 0x7C00);
            }
            let payload = (mant >> 13) as u16;
            let payload = if payload == 0 { 0x0200 } else { payload };
            return Self(sign | 0x7C00 | payload);
        }

        if exp == 0 {
            // f32 zero or subnormal (< 2^-126) always underflows to signed zero in binary16.
            return Self(sign);
        }

        let unbiased = exp - 127;
        if unbiased > 15 {
            return Self(sign | 0x7C00);
        }

        if unbiased >= -14 {
            // Normal binary16 result (or carry into 0x7C00 infinity on max-mantissa round-up).
            let exp16 = (unbiased + 15) as u32;
            let round_bias = 0x0FFF + ((mant >> 13) & 1);
            let rounded = (exp16 << 10) + ((mant + round_bias) >> 13);
            return Self(sign | (rounded as u16));
        }

        if unbiased < -25 {
            return Self(sign);
        }

        // Subnormal binary16 (or carry into smallest normal 0x0400).
        let sig = mant | 0x0080_0000;
        let shift = (-1 - unbiased) as u32; // 14..=24
        let q = sig >> shift;
        let rem = sig & ((1u32 << shift) - 1);
        let half = 1u32 << (shift - 1);
        let round_up = if rem > half || (rem == half && (q & 1) != 0) {
            1u32
        } else {
            0u32
        };
        Self(sign | ((q + round_up) as u16))
    }

    /// Converts an `f32` to `f16` using IEEE-754 round-to-nearest-even semantics.
    #[inline]
    #[must_use]
    pub const fn from_f32(value: f32) -> Self {
        Self::from_f32_const(value)
    }

    /// Converts an `f64` directly to `f16` using IEEE-754 round-to-nearest-even semantics
    /// without intermediate `f32` double-rounding.
    #[inline]
    #[must_use]
    pub const fn from_f64_const(value: f64) -> Self {
        let bits = value.to_bits();
        let sign = ((bits >> 48) & 0x8000) as u16;
        let exp = ((bits >> 52) & 0x7FF) as i32;
        let mant = bits & 0x000F_FFFF_FFFF_FFFFu64;

        if exp == 0x7FF {
            if mant == 0 {
                return Self(sign | 0x7C00);
            }
            let payload = (mant >> 42) as u16;
            let payload = if payload == 0 { 0x0200 } else { payload };
            return Self(sign | 0x7C00 | payload);
        }

        if exp == 0 {
            return Self(sign);
        }

        let unbiased = exp - 1023;
        if unbiased > 15 {
            return Self(sign | 0x7C00);
        }

        if unbiased >= -14 {
            let exp16 = (unbiased + 15) as u64;
            let q = mant >> 42;
            let rem = mant & ((1u64 << 42) - 1);
            let half = 1u64 << 41;
            let round_up = if rem > half || (rem == half && (q & 1) != 0) {
                1u64
            } else {
                0u64
            };
            let rounded = (exp16 << 10) + q + round_up;
            return Self(sign | (rounded as u16));
        }

        if unbiased < -25 {
            return Self(sign);
        }

        // Subnormal binary16: sig * 2^(unbiased - 52) / 2^-24 = sig / 2^(28 - unbiased).
        let sig = mant | (1u64 << 52);
        let shift = (28 - unbiased) as u32; // 43..=53
        let q = sig >> shift;
        let rem = sig & ((1u64 << shift) - 1);
        let half = 1u64 << (shift - 1);
        let round_up = if rem > half || (rem == half && (q & 1) != 0) {
            1u64
        } else {
            0u64
        };
        Self(sign | ((q + round_up) as u16))
    }

    /// Converts an `f64` directly to `f16` using IEEE-754 round-to-nearest-even semantics.
    #[inline]
    #[must_use]
    pub const fn from_f64(value: f64) -> Self {
        Self::from_f64_const(value)
    }

    /// Converts this `f16` losslessly to `f32`, preserving sign and NaN payload bits.
    #[inline]
    #[must_use]
    pub const fn to_f32(self) -> f32 {
        let sign = ((self.0 & 0x8000) as u32) << 16;
        let exp = ((self.0 >> 10) & 0x1F) as u32;
        let mant = (self.0 & 0x03FF) as u32;

        if exp == 0 {
            if mant == 0 {
                return f32::from_bits(sign);
            }
            // Subnormal: normalize mantissa (1..1024) into f32 normal.
            let shift = mant.leading_zeros() - 21; // 1..=10
            let f32_exp = 113 - shift;
            let f32_mant = ((mant << shift) & 0x03FF) << 13;
            return f32::from_bits(sign | (f32_exp << 23) | f32_mant);
        }

        if exp == 31 {
            if mant == 0 {
                return f32::from_bits(sign | 0x7F80_0000);
            }
            return f32::from_bits(sign | 0x7F80_0000 | (mant << 13));
        }

        let f32_exp = exp + 112;
        f32::from_bits(sign | (f32_exp << 23) | (mant << 13))
    }

    /// Converts this `f16` losslessly to `f64`, preserving sign and NaN payload bits.
    #[inline]
    #[must_use]
    pub const fn to_f64(self) -> f64 {
        let exp = ((self.0 >> 10) & 0x1F) as u64;
        let mant = (self.0 & 0x03FF) as u64;
        if exp == 31 && mant != 0 {
            let sign = ((self.0 & 0x8000) as u64) << 48;
            return f64::from_bits(sign | 0x7FF0_0000_0000_0000 | (mant << 42));
        }
        self.to_f32() as f64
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
    pub fn min(self, other: Self) -> Self {
        Self::from_f32(self.to_f32().min(other.to_f32()))
    }

    /// Returns the maximum of `self` and `other`, ignoring NaN if the other operand is non-NaN.
    #[inline]
    #[must_use]
    pub fn max(self, other: Self) -> Self {
        Self::from_f32(self.to_f32().max(other.to_f32()))
    }

    /// Restricts `self` to the interval `[min, max]`.
    #[inline]
    #[must_use]
    pub fn clamp(self, min: Self, max: Self) -> Self {
        Self::from_f32(self.to_f32().clamp(min.to_f32(), max.to_f32()))
    }
}

impl From<f16> for f32 {
    #[inline]
    fn from(value: f16) -> Self {
        value.to_f32()
    }
}

impl From<f16> for f64 {
    #[inline]
    fn from(value: f16) -> Self {
        value.to_f64()
    }
}

impl PartialEq for f16 {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Self::to_f32(*self) == Self::to_f32(*other)
    }
}

impl PartialOrd for f16 {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Self::to_f32(*self).partial_cmp(&Self::to_f32(*other))
    }
}

impl fmt::Debug for f16 {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&Self::to_f32(*self), f)
    }
}

impl fmt::Display for f16 {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&Self::to_f32(*self), f)
    }
}

impl fmt::LowerExp for f16 {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::LowerExp::fmt(&Self::to_f32(*self), f)
    }
}

impl fmt::UpperExp for f16 {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::UpperExp::fmt(&Self::to_f32(*self), f)
    }
}

impl FromStr for f16 {
    type Err = ParseFloatError;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse::<f64>().map(Self::from_f64)
    }
}

impl Neg for f16 {
    type Output = Self;

    #[inline]
    fn neg(self) -> Self::Output {
        Self(self.0 ^ 0x8000)
    }
}

impl Neg for &f16 {
    type Output = f16;

    #[inline]
    fn neg(self) -> Self::Output {
        f16(self.0 ^ 0x8000)
    }
}

impl Add for f16 {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        Self::from_f32(self.to_f32() + rhs.to_f32())
    }
}

impl Add<&f16> for f16 {
    type Output = Self;

    #[inline]
    fn add(self, rhs: &f16) -> Self::Output {
        self + *rhs
    }
}

impl AddAssign for f16 {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl Sub for f16 {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        Self::from_f32(self.to_f32() - rhs.to_f32())
    }
}

impl Sub<&f16> for f16 {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: &f16) -> Self::Output {
        self - *rhs
    }
}

impl SubAssign for f16 {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        *self = *self - rhs;
    }
}

impl Mul for f16 {
    type Output = Self;

    #[inline]
    fn mul(self, rhs: Self) -> Self::Output {
        Self::from_f32(self.to_f32() * rhs.to_f32())
    }
}

impl Mul<&f16> for f16 {
    type Output = Self;

    #[inline]
    fn mul(self, rhs: &f16) -> Self::Output {
        self * *rhs
    }
}

impl MulAssign for f16 {
    #[inline]
    fn mul_assign(&mut self, rhs: Self) {
        *self = *self * rhs;
    }
}

impl Div for f16 {
    type Output = Self;

    #[inline]
    fn div(self, rhs: Self) -> Self::Output {
        Self::from_f32(self.to_f32() / rhs.to_f32())
    }
}

impl Div<&f16> for f16 {
    type Output = Self;

    #[inline]
    fn div(self, rhs: &f16) -> Self::Output {
        self / *rhs
    }
}

impl DivAssign for f16 {
    #[inline]
    fn div_assign(&mut self, rhs: Self) {
        *self = *self / rhs;
    }
}

impl Rem for f16 {
    type Output = Self;

    #[inline]
    fn rem(self, rhs: Self) -> Self::Output {
        Self::from_f32(self.to_f32() % rhs.to_f32())
    }
}

impl Rem<&f16> for f16 {
    type Output = Self;

    #[inline]
    fn rem(self, rhs: &f16) -> Self::Output {
        self % *rhs
    }
}

impl RemAssign for f16 {
    #[inline]
    fn rem_assign(&mut self, rhs: Self) {
        *self = *self % rhs;
    }
}

impl Sum for f16 {
    #[inline]
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, |acc, x| acc + x)
    }
}

impl<'a> Sum<&'a Self> for f16 {
    #[inline]
    fn sum<I: Iterator<Item = &'a Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, |acc, &x| acc + x)
    }
}

impl Product for f16 {
    #[inline]
    fn product<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::ONE, |acc, x| acc * x)
    }
}

impl<'a> Product<&'a Self> for f16 {
    #[inline]
    fn product<I: Iterator<Item = &'a Self>>(iter: I) -> Self {
        iter.fold(Self::ONE, |acc, &x| acc * x)
    }
}

impl Zero for f16 {
    #[inline]
    fn zero() -> Self {
        Self::ZERO
    }

    #[inline]
    fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }
}

impl One for f16 {
    #[inline]
    fn one() -> Self {
        Self::ONE
    }
}

impl Bounded for f16 {
    #[inline]
    fn min_value() -> Self {
        Self::MIN
    }

    #[inline]
    fn max_value() -> Self {
        Self::MAX
    }
}

impl ToPrimitive for f16 {
    #[inline]
    fn to_i64(&self) -> Option<i64> {
        Self::to_f32(*self).to_i64()
    }

    #[inline]
    fn to_u64(&self) -> Option<u64> {
        Self::to_f32(*self).to_u64()
    }

    #[inline]
    fn to_i8(&self) -> Option<i8> {
        Self::to_f32(*self).to_i8()
    }

    #[inline]
    fn to_u8(&self) -> Option<u8> {
        Self::to_f32(*self).to_u8()
    }

    #[inline]
    fn to_i16(&self) -> Option<i16> {
        Self::to_f32(*self).to_i16()
    }

    #[inline]
    fn to_u16(&self) -> Option<u16> {
        Self::to_f32(*self).to_u16()
    }

    #[inline]
    fn to_i32(&self) -> Option<i32> {
        Self::to_f32(*self).to_i32()
    }

    #[inline]
    fn to_u32(&self) -> Option<u32> {
        Self::to_f32(*self).to_u32()
    }

    #[inline]
    fn to_f32(&self) -> Option<f32> {
        Some(Self::to_f32(*self))
    }

    #[inline]
    fn to_f64(&self) -> Option<f64> {
        Some(Self::to_f64(*self))
    }
}

impl FromPrimitive for f16 {
    #[inline]
    fn from_i64(n: i64) -> Option<Self> {
        n.to_f32().map(Self::from_f32)
    }

    #[inline]
    fn from_u64(n: u64) -> Option<Self> {
        n.to_f32().map(Self::from_f32)
    }

    #[inline]
    fn from_i8(n: i8) -> Option<Self> {
        n.to_f32().map(Self::from_f32)
    }

    #[inline]
    fn from_u8(n: u8) -> Option<Self> {
        n.to_f32().map(Self::from_f32)
    }

    #[inline]
    fn from_i16(n: i16) -> Option<Self> {
        n.to_f32().map(Self::from_f32)
    }

    #[inline]
    fn from_u16(n: u16) -> Option<Self> {
        n.to_f32().map(Self::from_f32)
    }

    #[inline]
    fn from_i32(n: i32) -> Option<Self> {
        n.to_f32().map(Self::from_f32)
    }

    #[inline]
    fn from_u32(n: u32) -> Option<Self> {
        n.to_f32().map(Self::from_f32)
    }

    #[inline]
    fn from_f32(n: f32) -> Option<Self> {
        Some(Self::from_f32(n))
    }

    #[inline]
    fn from_f64(n: f64) -> Option<Self> {
        Some(Self::from_f64(n))
    }
}

impl NumCast for f16 {
    #[inline]
    fn from<T: ToPrimitive>(n: T) -> Option<Self> {
        n.to_f32().map(Self::from_f32)
    }
}

impl Num for f16 {
    type FromStrRadixErr = <f32 as Num>::FromStrRadixErr;

    #[inline]
    fn from_str_radix(str: &str, radix: u32) -> Result<Self, Self::FromStrRadixErr> {
        Ok(Self::from_f32(f32::from_str_radix(str, radix)?))
    }
}

impl Signed for f16 {
    #[inline]
    fn abs(&self) -> Self {
        Self::abs(*self)
    }

    #[inline]
    fn abs_sub(&self, other: &Self) -> Self {
        Self::from_f32((Self::to_f32(*self) - Self::to_f32(*other)).max(0.0))
    }

    #[inline]
    fn signum(&self) -> Self {
        Self::signum(*self)
    }

    #[inline]
    fn is_positive(&self) -> bool {
        self.is_sign_positive()
    }

    #[inline]
    fn is_negative(&self) -> bool {
        self.is_sign_negative()
    }
}

impl FloatCore for f16 {
    #[inline]
    fn infinity() -> Self {
        Self::INFINITY
    }

    #[inline]
    fn neg_infinity() -> Self {
        Self::NEG_INFINITY
    }

    #[inline]
    fn nan() -> Self {
        Self::NAN
    }

    #[inline]
    fn neg_zero() -> Self {
        Self::NEG_ZERO
    }

    #[inline]
    fn min_value() -> Self {
        Self::MIN
    }

    #[inline]
    fn min_positive_value() -> Self {
        Self::MIN_POSITIVE
    }

    #[inline]
    fn epsilon() -> Self {
        Self::EPSILON
    }

    #[inline]
    fn max_value() -> Self {
        Self::MAX
    }

    #[inline]
    fn is_nan(self) -> bool {
        Self::is_nan(self)
    }

    #[inline]
    fn is_infinite(self) -> bool {
        Self::is_infinite(self)
    }

    #[inline]
    fn is_finite(self) -> bool {
        Self::is_finite(self)
    }

    #[inline]
    fn is_normal(self) -> bool {
        Self::is_normal(self)
    }

    #[inline]
    fn classify(self) -> FpCategory {
        Self::classify(self)
    }

    #[inline]
    fn floor(self) -> Self {
        Self::from_f32(FloatCore::floor(self.to_f32()))
    }

    #[inline]
    fn ceil(self) -> Self {
        Self::from_f32(FloatCore::ceil(self.to_f32()))
    }

    #[inline]
    fn round(self) -> Self {
        Self::from_f32(FloatCore::round(self.to_f32()))
    }

    #[inline]
    fn trunc(self) -> Self {
        Self::from_f32(FloatCore::trunc(self.to_f32()))
    }

    #[inline]
    fn fract(self) -> Self {
        Self::from_f32(FloatCore::fract(self.to_f32()))
    }

    #[inline]
    fn abs(self) -> Self {
        Self::abs(self)
    }

    #[inline]
    fn signum(self) -> Self {
        Self::signum(self)
    }

    #[inline]
    fn is_sign_positive(self) -> bool {
        Self::is_sign_positive(self)
    }

    #[inline]
    fn is_sign_negative(self) -> bool {
        Self::is_sign_negative(self)
    }

    #[inline]
    fn min(self, other: Self) -> Self {
        Self::min(self, other)
    }

    #[inline]
    fn max(self, other: Self) -> Self {
        Self::max(self, other)
    }

    #[inline]
    fn recip(self) -> Self {
        Self::from_f32(FloatCore::recip(self.to_f32()))
    }

    #[inline]
    fn powi(self, exp: i32) -> Self {
        Self::from_f32(FloatCore::powi(self.to_f32(), exp))
    }

    #[inline]
    fn to_degrees(self) -> Self {
        Self::from_f32(FloatCore::to_degrees(self.to_f32()))
    }

    #[inline]
    fn to_radians(self) -> Self {
        Self::from_f32(FloatCore::to_radians(self.to_f32()))
    }

    #[inline]
    fn integer_decode(self) -> (u64, i16, i8) {
        FloatCore::integer_decode(self.to_f32())
    }
}

impl Float for f16 {
    #[inline]
    fn nan() -> Self {
        Self::NAN
    }

    #[inline]
    fn infinity() -> Self {
        Self::INFINITY
    }

    #[inline]
    fn neg_infinity() -> Self {
        Self::NEG_INFINITY
    }

    #[inline]
    fn neg_zero() -> Self {
        Self::NEG_ZERO
    }

    #[inline]
    fn min_value() -> Self {
        Self::MIN
    }

    #[inline]
    fn min_positive_value() -> Self {
        Self::MIN_POSITIVE
    }

    #[inline]
    fn epsilon() -> Self {
        Self::EPSILON
    }

    #[inline]
    fn max_value() -> Self {
        Self::MAX
    }

    #[inline]
    fn is_nan(self) -> bool {
        Self::is_nan(self)
    }

    #[inline]
    fn is_infinite(self) -> bool {
        Self::is_infinite(self)
    }

    #[inline]
    fn is_finite(self) -> bool {
        Self::is_finite(self)
    }

    #[inline]
    fn is_normal(self) -> bool {
        Self::is_normal(self)
    }

    #[inline]
    fn classify(self) -> FpCategory {
        Self::classify(self)
    }

    #[inline]
    fn floor(self) -> Self {
        Self::from_f32(Float::floor(self.to_f32()))
    }

    #[inline]
    fn ceil(self) -> Self {
        Self::from_f32(Float::ceil(self.to_f32()))
    }

    #[inline]
    fn round(self) -> Self {
        Self::from_f32(Float::round(self.to_f32()))
    }

    #[inline]
    fn trunc(self) -> Self {
        Self::from_f32(Float::trunc(self.to_f32()))
    }

    #[inline]
    fn fract(self) -> Self {
        Self::from_f32(Float::fract(self.to_f32()))
    }

    #[inline]
    fn abs(self) -> Self {
        Self::abs(self)
    }

    #[inline]
    fn signum(self) -> Self {
        Self::signum(self)
    }

    #[inline]
    fn is_sign_positive(self) -> bool {
        Self::is_sign_positive(self)
    }

    #[inline]
    fn is_sign_negative(self) -> bool {
        Self::is_sign_negative(self)
    }

    #[inline]
    fn mul_add(self, a: Self, b: Self) -> Self {
        Self::from_f32(Float::mul_add(self.to_f32(), a.to_f32(), b.to_f32()))
    }

    #[inline]
    fn recip(self) -> Self {
        Self::from_f32(Float::recip(self.to_f32()))
    }

    #[inline]
    fn powi(self, n: i32) -> Self {
        Self::from_f32(Float::powi(self.to_f32(), n))
    }

    #[inline]
    fn powf(self, n: Self) -> Self {
        Self::from_f32(Float::powf(self.to_f32(), n.to_f32()))
    }

    #[inline]
    fn sqrt(self) -> Self {
        Self::from_f32(Float::sqrt(self.to_f32()))
    }

    #[inline]
    fn exp(self) -> Self {
        Self::from_f32(Float::exp(self.to_f32()))
    }

    #[inline]
    fn exp2(self) -> Self {
        Self::from_f32(Float::exp2(self.to_f32()))
    }

    #[inline]
    fn ln(self) -> Self {
        Self::from_f32(Float::ln(self.to_f32()))
    }

    #[inline]
    fn log(self, base: Self) -> Self {
        Self::from_f32(Float::log(self.to_f32(), base.to_f32()))
    }

    #[inline]
    fn log2(self) -> Self {
        Self::from_f32(Float::log2(self.to_f32()))
    }

    #[inline]
    fn log10(self) -> Self {
        Self::from_f32(Float::log10(self.to_f32()))
    }

    #[inline]
    fn to_degrees(self) -> Self {
        Self::from_f32(Float::to_degrees(self.to_f32()))
    }

    #[inline]
    fn to_radians(self) -> Self {
        Self::from_f32(Float::to_radians(self.to_f32()))
    }

    #[inline]
    fn max(self, other: Self) -> Self {
        Self::max(self, other)
    }

    #[inline]
    fn min(self, other: Self) -> Self {
        Self::min(self, other)
    }

    #[inline]
    fn abs_sub(self, other: Self) -> Self {
        Self::from_f32((self.to_f32() - other.to_f32()).max(0.0))
    }

    #[inline]
    fn cbrt(self) -> Self {
        Self::from_f32(Float::cbrt(self.to_f32()))
    }

    #[inline]
    fn hypot(self, other: Self) -> Self {
        Self::from_f32(Float::hypot(self.to_f32(), other.to_f32()))
    }

    #[inline]
    fn sin(self) -> Self {
        Self::from_f32(Float::sin(self.to_f32()))
    }

    #[inline]
    fn cos(self) -> Self {
        Self::from_f32(Float::cos(self.to_f32()))
    }

    #[inline]
    fn tan(self) -> Self {
        Self::from_f32(Float::tan(self.to_f32()))
    }

    #[inline]
    fn asin(self) -> Self {
        Self::from_f32(Float::asin(self.to_f32()))
    }

    #[inline]
    fn acos(self) -> Self {
        Self::from_f32(Float::acos(self.to_f32()))
    }

    #[inline]
    fn atan(self) -> Self {
        Self::from_f32(Float::atan(self.to_f32()))
    }

    #[inline]
    fn atan2(self, other: Self) -> Self {
        Self::from_f32(Float::atan2(self.to_f32(), other.to_f32()))
    }

    #[inline]
    fn sin_cos(self) -> (Self, Self) {
        let (s, c) = Float::sin_cos(self.to_f32());
        (Self::from_f32(s), Self::from_f32(c))
    }

    #[inline]
    fn exp_m1(self) -> Self {
        Self::from_f32(Float::exp_m1(self.to_f32()))
    }

    #[inline]
    fn ln_1p(self) -> Self {
        Self::from_f32(Float::ln_1p(self.to_f32()))
    }

    #[inline]
    fn sinh(self) -> Self {
        Self::from_f32(Float::sinh(self.to_f32()))
    }

    #[inline]
    fn cosh(self) -> Self {
        Self::from_f32(Float::cosh(self.to_f32()))
    }

    #[inline]
    fn tanh(self) -> Self {
        Self::from_f32(Float::tanh(self.to_f32()))
    }

    #[inline]
    fn asinh(self) -> Self {
        Self::from_f32(Float::asinh(self.to_f32()))
    }

    #[inline]
    fn acosh(self) -> Self {
        Self::from_f32(Float::acosh(self.to_f32()))
    }

    #[inline]
    fn atanh(self) -> Self {
        Self::from_f32(Float::atanh(self.to_f32()))
    }

    #[inline]
    fn integer_decode(self) -> (u64, i16, i8) {
        Float::integer_decode(self.to_f32())
    }
}

impl FloatConst for f16 {
    #[inline]
    fn E() -> Self {
        Self::from_f32_const(core::f32::consts::E)
    }

    #[inline]
    fn FRAC_1_PI() -> Self {
        Self::from_f32_const(core::f32::consts::FRAC_1_PI)
    }

    #[inline]
    fn FRAC_1_SQRT_2() -> Self {
        Self::from_f32_const(core::f32::consts::FRAC_1_SQRT_2)
    }

    #[inline]
    fn FRAC_2_PI() -> Self {
        Self::from_f32_const(core::f32::consts::FRAC_2_PI)
    }

    #[inline]
    fn FRAC_2_SQRT_PI() -> Self {
        Self::from_f32_const(core::f32::consts::FRAC_2_SQRT_PI)
    }

    #[inline]
    fn FRAC_PI_2() -> Self {
        Self::from_f32_const(core::f32::consts::FRAC_PI_2)
    }

    #[inline]
    fn FRAC_PI_3() -> Self {
        Self::from_f32_const(core::f32::consts::FRAC_PI_3)
    }

    #[inline]
    fn FRAC_PI_4() -> Self {
        Self::from_f32_const(core::f32::consts::FRAC_PI_4)
    }

    #[inline]
    fn FRAC_PI_6() -> Self {
        Self::from_f32_const(core::f32::consts::FRAC_PI_6)
    }

    #[inline]
    fn FRAC_PI_8() -> Self {
        Self::from_f32_const(core::f32::consts::FRAC_PI_8)
    }

    #[inline]
    fn LN_10() -> Self {
        Self::from_f32_const(core::f32::consts::LN_10)
    }

    #[inline]
    fn LN_2() -> Self {
        Self::from_f32_const(core::f32::consts::LN_2)
    }

    #[inline]
    fn LOG10_E() -> Self {
        Self::from_f32_const(core::f32::consts::LOG10_E)
    }

    #[inline]
    fn LOG2_E() -> Self {
        Self::from_f32_const(core::f32::consts::LOG2_E)
    }

    #[inline]
    fn PI() -> Self {
        Self::from_f32_const(core::f32::consts::PI)
    }

    #[inline]
    fn SQRT_2() -> Self {
        Self::from_f32_const(core::f32::consts::SQRT_2)
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use core::num::FpCategory;
    use num_traits::{Float, FromPrimitive, ToPrimitive};

    use super::f16;

    #[test]
    fn f16_exhaustive_roundtrip_all_65536_bit_patterns() {
        for bits in 0u16..=u16::MAX {
            let h = f16::from_bits(bits);
            let f = h.to_f32();
            let d = h.to_f64();
            let back32 = f16::from_f32(f);
            let back64 = f16::from_f64(d);

            if h.is_nan() {
                assert!(f.is_nan(), "bits {bits:#06x} must convert to f32 NaN");
                assert!(d.is_nan(), "bits {bits:#06x} must convert to f64 NaN");
                assert!(back32.is_nan(), "bits {bits:#06x} must stay NaN via f32");
                assert!(back64.is_nan(), "bits {bits:#06x} must stay NaN via f64");
                assert_eq!(
                    back32.to_bits(),
                    bits,
                    "NaN payload mismatch via f32 for {bits:#06x}"
                );
                assert_eq!(
                    back64.to_bits(),
                    bits,
                    "NaN payload mismatch via f64 for {bits:#06x}"
                );
            } else {
                assert_eq!(
                    back32.to_bits(),
                    bits,
                    "f32 roundtrip mismatch for {bits:#06x}"
                );
                assert_eq!(
                    back64.to_bits(),
                    bits,
                    "f64 roundtrip mismatch for {bits:#06x}"
                );
                assert_eq!(f as f64, d, "to_f32 vs to_f64 mismatch for {bits:#06x}");
            }
        }
    }

    #[test]
    fn f16_special_values_and_categories() {
        assert_eq!(f16::ZERO.to_f32().to_bits(), 0x0000_0000);
        assert_eq!(f16::NEG_ZERO.to_f32().to_bits(), 0x8000_0000);
        assert_eq!(f16::ZERO, f16::NEG_ZERO);
        assert_eq!(f16::ONE.to_f32(), 1.0);
        assert_eq!(f16::NEG_ONE.to_f32(), -1.0);
        assert_eq!(f16::MAX.to_f32(), 65504.0);
        assert_eq!(f16::MIN.to_f32(), -65504.0);
        assert_eq!(f16::MIN_POSITIVE.to_f32(), 2.0f32.powi(-14));
        assert_eq!(f16::from_bits(0x0001).to_f32(), 2.0f32.powi(-24));
        assert_eq!(f16::from_bits(0x03FF).to_f32(), 1023.0 * 2.0f32.powi(-24));
        assert!(f16::INFINITY.is_infinite() && f16::INFINITY.is_sign_positive());
        assert!(f16::NEG_INFINITY.is_infinite() && f16::NEG_INFINITY.is_sign_negative());
        assert!(f16::NAN.is_nan() && f16::NAN != f16::NAN);

        assert_eq!(f16::ZERO.classify(), FpCategory::Zero);
        assert_eq!(f16::from_bits(0x0001).classify(), FpCategory::Subnormal);
        assert_eq!(f16::ONE.classify(), FpCategory::Normal);
        assert_eq!(f16::INFINITY.classify(), FpCategory::Infinite);
        assert_eq!(f16::NAN.classify(), FpCategory::Nan);
    }

    #[test]
    fn f16_round_to_nearest_even_and_edge_cases() {
        // Ties to even at 1.0 (mantissa 0 = even, ULP = 2^-10, half-ULP = 2^-11).
        let half_ulp = 2.0f32.powi(-11);
        assert_eq!(f16::from_f32(1.0 + half_ulp).to_bits(), 0x3C00); // ties to even -> 1.0
        assert_eq!(f16::from_f32(1.0 + half_ulp + 1e-7).to_bits(), 0x3C01); // > half -> up
                                                                            // Ties to even at 1.0 + 2^-10 (mantissa 1 = odd -> rounds up to 2).
        let one_plus_ulp = f16::from_bits(0x3C01).to_f32();
        assert_eq!(f16::from_f32(one_plus_ulp + half_ulp).to_bits(), 0x3C02);

        // Overflow boundary: MAX = 65504, halfway to 65536 is 65520 (mantissa 0x3FF odd -> Inf).
        assert_eq!(f16::from_f32(65519.0).to_bits(), f16::MAX.to_bits());
        assert_eq!(f16::from_f32(65520.0).to_bits(), f16::INFINITY.to_bits());
        assert_eq!(
            f16::from_f32(-65520.0).to_bits(),
            f16::NEG_INFINITY.to_bits()
        );
        assert_eq!(f16::from_f64(65519.999999999).to_bits(), f16::MAX.to_bits());
        assert_eq!(f16::from_f64(65520.0).to_bits(), f16::INFINITY.to_bits());

        // Underflow / subnormal boundary: smallest subnormal = 2^-24, halfway = 2^-25.
        let half_min_sub = 2.0f32.powi(-25);
        assert_eq!(f16::from_f32(half_min_sub).to_bits(), 0x0000); // ties to even -> +0.0
        assert_eq!(f16::from_f32(-half_min_sub).to_bits(), 0x8000); // ties to even -> -0.0
        assert_eq!(
            f16::from_f32(f32::from_bits(half_min_sub.to_bits() + 1)).to_bits(),
            0x0001
        );
        // Subnormal carry into smallest normal (0x03FF + 0.5 ULP = (1023.5)*2^-24 -> 0x0400).
        let sub_to_norm_mid = 1023.5 * 2.0f32.powi(-24);
        assert_eq!(f16::from_f32(sub_to_norm_mid).to_bits(), 0x0400);
        assert_eq!(f16::from_f64(1023.5 * 2.0f64.powi(-24)).to_bits(), 0x0400);

        // No double rounding in from_f64: value slightly below midpoint (1.0 + 2^-10 + 2^-11)
        // that rounds up to the exact midpoint in f32 must still round down to 0x3C01 in f64->f16!
        let f64_mid = 1.0f64 + 2.0f64.powi(-10) + 2.0f64.powi(-11);
        let just_below_mid = f64::from_bits(f64_mid.to_bits() - 1);
        assert_eq!(just_below_mid as f32, f64_mid as f32); // confirms f32 would double-round
        assert_eq!(f16::from_f64(just_below_mid).to_bits(), 0x3C01);
        assert_eq!(f16::from_f64(f64_mid).to_bits(), 0x3C02);

        // Low-bit-only f32/f64 NaNs must not collapse into Infinity.
        let low_nan_f32 = f32::from_bits(0x7F80_0001);
        assert!(f16::from_f32(low_nan_f32).is_nan());
        let low_nan_f64 = f64::from_bits(0x7FF0_0000_0000_0001);
        assert!(f16::from_f64(low_nan_f64).is_nan());
    }

    #[test]
    fn f16_formatting_parsing_and_traits() {
        assert_eq!(format!("{}", f16::ONE), "1");
        assert_eq!(format!("{:?}", f16::ONE), "1.0");
        assert_eq!(format!("{:e}", f16::from_f32(16.0)), "1.6e1");
        assert_eq!("1.5".parse::<f16>().unwrap(), f16::from_f32(1.5));
        assert_eq!((f16::from_f32(2.0) + f16::from_f32(3.5)).to_f32(), 5.5);
        assert_eq!((-f16::from_f32(2.5)).to_f32(), -2.5);
        assert_eq!(f16::from_f32(4.0).sqrt(), f16::from_f32(2.0));
        assert_eq!(f16::from_i64(42).unwrap().to_i32().unwrap(), 42);
    }
}
