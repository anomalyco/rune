//! Power functions (`pow`, `powf`) implementing IEEE-754-2008 `pow` special-value rules.

use crate::bits::SIGN64;
use crate::bits::fabs;
use crate::bits::ldexp;
use crate::bits::normalize_f64;
use crate::bits::trunc;
use crate::dd::two_prod;
use crate::exp::exp2_dd_to_f64;
use crate::log::log2_dd;
use crate::roots::sqrt;

const TWO_53: f64 = f64::from_bits(0x4340_0000_0000_0000);

#[derive(Clone, Copy, PartialEq, Eq)]
enum IntKind {
    NotInt,
    Odd,
    Even,
}

#[inline]
fn classify_int(y: f64) -> IntKind {
    let ay = fabs(y);
    if ay >= TWO_53 {
        return IntKind::Even;
    }
    if trunc(ay) != ay {
        return IntKind::NotInt;
    }
    if ((ay as u64) & 1) == 1 {
        IntKind::Odd
    } else {
        IntKind::Even
    }
}

/// Computes `x` raised to the power `y` (`x^y`).
///
/// Follows IEEE-754-2008 / C99 special cases: `pow(x, ±0.0) == 1.0`, `pow(1.0, y) == 1.0`, and
/// `pow(-1.0, ±inf) == 1.0` even when the other operand is `NaN` or infinite.
pub fn pow(x: f64, y: f64) -> f64 {
    if y == 0.0 || x == 1.0 {
        return 1.0;
    }
    if x.is_nan() || y.is_nan() {
        return f64::NAN;
    }
    if y == 1.0 {
        return x;
    }
    let ax = fabs(x);
    let xneg = (x.to_bits() & SIGN64) != 0;
    if y.is_infinite() {
        if ax == 1.0 {
            return 1.0;
        }
        return if (ax > 1.0) == (y > 0.0) {
            f64::INFINITY
        } else {
            0.0
        };
    }
    let ik = classify_int(y);
    if ax == 0.0 {
        let mag = if y < 0.0 { f64::INFINITY } else { 0.0 };
        return if xneg && ik == IntKind::Odd { -mag } else { mag };
    }
    if x.is_infinite() {
        let mag = if y > 0.0 { f64::INFINITY } else { 0.0 };
        return if xneg && ik == IntKind::Odd { -mag } else { mag };
    }
    if x == -1.0 {
        return match ik {
            IntKind::Even => 1.0,
            IntKind::Odd => -1.0,
            IntKind::NotInt => f64::NAN,
        };
    }
    if xneg && ik == IntKind::NotInt {
        return f64::NAN;
    }
    let sign = if xneg && ik == IntKind::Odd { -1.0 } else { 1.0 };
    let ay = fabs(y);
    // Since `ax != 1.0`, `|log2(ax)| >= 2^-53 / ln(2) > 1.6e-16`, so `|y| > 1e20` always overflows
    // or underflows. Checking here also prevents Dekker splitting overflow in `two_prod`.
    if ay > 1.0e20 {
        let ovf = (ax > 1.0) == (y > 0.0);
        return sign * if ovf { f64::INFINITY } else { 0.0 };
    }
    // `|y * ln(ax)| <= 1074 * ln(2) * 1e-20 << 0.5 * 2^-53`, so the result always rounds to 1.
    if ay < 1.0e-20 {
        return sign;
    }
    if y == 2.0 {
        return ax * ax;
    }
    if y == -1.0 {
        return 1.0 / x;
    }
    if y == 0.5 {
        return sign * sqrt(ax);
    }
    let (m_int, e) = normalize_f64(ax.to_bits());
    if m_int == (1_u64 << 52) {
        if ik != IntKind::NotInt {
            let prod = f64::from(e) * y;
            if prod >= 1024.0 {
                return sign * f64::INFINITY;
            }
            if prod <= -1075.0 {
                return sign * 0.0;
            }
            return sign * ldexp(1.0, prod as i32);
        }
        return sign * exp2_dd_to_f64(two_prod(f64::from(e), y));
    }
    sign * exp2_dd_to_f64(log2_dd(ax).mul_f64(y))
}

/// Computes `x` raised to the power `y` (`f32`).
#[inline]
pub fn powf(x: f32, y: f32) -> f32 {
    pow(f64::from(x), f64::from(y)) as f32
}
