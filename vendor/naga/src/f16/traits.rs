//! Standard library and `num_traits` implementations for [`super::f16`].

use core::{
    cmp::Ordering,
    fmt,
    iter::{Product, Sum},
    num::FpCategory,
    ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Rem, RemAssign, Sub, SubAssign},
};

use num_traits::{
    float::{Float, FloatConst, FloatCore},
    Bounded, FromPrimitive, Num, NumCast, One, Signed, ToPrimitive, Zero,
};

use super::f16;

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

macro_rules! impl_fmt {
    ($($trait_name:ident),+ $(,)?) => {
        $(
            impl fmt::$trait_name for f16 {
                #[inline]
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    fmt::$trait_name::fmt(&Self::to_f32(*self), f)
                }
            }
        )+
    };
}

impl_fmt!(Debug, Display, LowerExp, UpperExp);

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

macro_rules! impl_bin_op {
    ($trait_name:ident, $fn_name:ident, $assign_trait:ident, $assign_fn:ident, $op:tt) => {
        impl $trait_name for f16 {
            type Output = Self;

            #[inline]
            fn $fn_name(self, rhs: Self) -> Self::Output {
                Self::from_f32(self.to_f32() $op rhs.to_f32())
            }
        }

        impl $trait_name<&f16> for f16 {
            type Output = Self;

            #[inline]
            fn $fn_name(self, rhs: &f16) -> Self::Output {
                self $op *rhs
            }
        }

        impl $assign_trait for f16 {
            #[inline]
            fn $assign_fn(&mut self, rhs: Self) {
                *self = *self $op rhs;
            }
        }
    };
}

impl_bin_op!(Add, add, AddAssign, add_assign, +);
impl_bin_op!(Sub, sub, SubAssign, sub_assign, -);
impl_bin_op!(Mul, mul, MulAssign, mul_assign, *);
impl_bin_op!(Div, div, DivAssign, div_assign, /);
impl_bin_op!(Rem, rem, RemAssign, rem_assign, %);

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

macro_rules! forward_to_prim {
    ($($method:ident -> $ty:ty),+ $(,)?) => {
        $(
            #[inline]
            fn $method(&self) -> Option<$ty> {
                Self::to_f32(*self).$method()
            }
        )+
    };
}

impl ToPrimitive for f16 {
    forward_to_prim!(
        to_i64 -> i64,
        to_u64 -> u64,
        to_i8 -> i8,
        to_u8 -> u8,
        to_i16 -> i16,
        to_u16 -> u16,
        to_i32 -> i32,
        to_u32 -> u32,
    );

    #[inline]
    fn to_f32(&self) -> Option<f32> {
        Some(Self::to_f32(*self))
    }

    #[inline]
    fn to_f64(&self) -> Option<f64> {
        Some(Self::to_f64(*self))
    }
}

macro_rules! forward_from_int {
    ($($method:ident($ty:ty)),+ $(,)?) => {
        $(
            #[inline]
            fn $method(n: $ty) -> Option<Self> {
                n.to_f32().map(Self::from_f32)
            }
        )+
    };
}

impl FromPrimitive for f16 {
    forward_from_int!(
        from_i64(i64),
        from_u64(u64),
        from_i8(i8),
        from_u8(u8),
        from_i16(i16),
        from_u16(u16),
        from_i32(i32),
        from_u32(u32),
    );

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
        n.to_f64().map(Self::from_f64)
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

macro_rules! forward_float_consts {
    () => {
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
    };
}

macro_rules! forward_unary_f32 {
    ($trait_path:ident; $($method:ident),+ $(,)?) => {
        $(
            #[inline]
            fn $method(self) -> Self {
                Self::from_f32($trait_path::$method(self.to_f32()))
            }
        )+
    };
}

impl FloatCore for f16 {
    forward_float_consts!();
    forward_unary_f32!(FloatCore; floor, ceil, round, trunc, fract, recip, to_degrees, to_radians);

    #[inline]
    fn powi(self, exp: i32) -> Self {
        Self::from_f32(FloatCore::powi(self.to_f32(), exp))
    }

    #[inline]
    fn integer_decode(self) -> (u64, i16, i8) {
        FloatCore::integer_decode(self.to_f32())
    }
}

impl Float for f16 {
    forward_float_consts!();
    forward_unary_f32!(
        Float;
        floor, ceil, round, trunc, fract, recip, sqrt, exp, exp2, ln, log2, log10,
        to_degrees, to_radians, cbrt, sin, cos, tan, asin, acos, atan, exp_m1, ln_1p,
        sinh, cosh, tanh, asinh, acosh, atanh,
    );

    #[inline]
    fn mul_add(self, a: Self, b: Self) -> Self {
        Self::from_f32(Float::mul_add(self.to_f32(), a.to_f32(), b.to_f32()))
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
    fn log(self, base: Self) -> Self {
        Self::from_f32(Float::log(self.to_f32(), base.to_f32()))
    }

    #[inline]
    fn abs_sub(self, other: Self) -> Self {
        Self::from_f32((self.to_f32() - other.to_f32()).max(0.0))
    }

    #[inline]
    fn hypot(self, other: Self) -> Self {
        Self::from_f32(Float::hypot(self.to_f32(), other.to_f32()))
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
    fn integer_decode(self) -> (u64, i16, i8) {
        Float::integer_decode(self.to_f32())
    }
}

macro_rules! forward_float_const {
    ($($name:ident),+ $(,)?) => {
        $(
            #[inline]
            fn $name() -> Self {
                Self::from_f32_const(core::f32::consts::$name)
            }
        )+
    };
}

impl FloatConst for f16 {
    forward_float_const!(
        E,
        FRAC_1_PI,
        FRAC_1_SQRT_2,
        FRAC_2_PI,
        FRAC_2_SQRT_PI,
        FRAC_PI_2,
        FRAC_PI_3,
        FRAC_PI_4,
        FRAC_PI_6,
        FRAC_PI_8,
        LN_10,
        LN_2,
        LOG10_E,
        LOG2_E,
        PI,
        SQRT_2,
    );
}
