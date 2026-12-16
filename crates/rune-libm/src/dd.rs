//! Pure IEEE-754 double-double arithmetic (~106 bits of significand precision).
//!
//! Uses Knuth's error-free `TwoSum` and Dekker/Veltkamp splitting for `TwoProd` so every product
//! stays deterministic across targets with or without hardware FMA instructions. Callers keep
//! operands within `|a|, |b| <= 2^995` and `|a * b| >= 2^-969` so splitting neither overflows nor
//! underflows.

const SPLIT: f64 = 134_217_729.0; // 2^27 + 1

/// Unevaluated sum `hi + lo` representing an extended-precision real value with `|lo| <= 0.5 ulp(hi)`.
#[derive(Clone, Copy)]
pub(crate) struct Dd {
    pub(crate) hi: f64,
    pub(crate) lo: f64,
}

impl Dd {
    #[inline(always)]
    pub(crate) const fn new(hi: f64, lo: f64) -> Self {
        Self { hi, lo }
    }

    #[inline(always)]
    pub(crate) const fn from_f64(hi: f64) -> Self {
        Self { hi, lo: 0.0 }
    }

    #[inline(always)]
    pub(crate) const fn from_bits(hi: u64, lo: u64) -> Self {
        Self {
            hi: f64::from_bits(hi),
            lo: f64::from_bits(lo),
        }
    }

    #[inline(always)]
    pub(crate) fn neg(self) -> Self {
        Self {
            hi: -self.hi,
            lo: -self.lo,
        }
    }

    #[inline(always)]
    pub(crate) fn to_f64(self) -> f64 {
        self.hi + self.lo
    }

    #[inline(always)]
    pub(crate) fn add(self, rhs: Self) -> Self {
        let s = two_sum(self.hi, rhs.hi);
        let t = two_sum(self.lo, rhs.lo);
        let v = quick_two_sum(s.hi, s.lo + t.hi);
        quick_two_sum(v.hi, t.lo + v.lo)
    }

    #[inline(always)]
    pub(crate) fn add_f64(self, rhs: f64) -> Self {
        let s = two_sum(self.hi, rhs);
        quick_two_sum(s.hi, s.lo + self.lo)
    }

    #[inline(always)]
    pub(crate) fn sub(self, rhs: Self) -> Self {
        self.add(rhs.neg())
    }

    #[inline(always)]
    pub(crate) fn mul(self, rhs: Self) -> Self {
        let p = two_prod(self.hi, rhs.hi);
        let err = p.lo + (self.hi * rhs.lo + self.lo * rhs.hi);
        quick_two_sum(p.hi, err)
    }

    #[inline(always)]
    pub(crate) fn mul_f64(self, rhs: f64) -> Self {
        let p = two_prod(self.hi, rhs);
        quick_two_sum(p.hi, p.lo + self.lo * rhs)
    }

    #[inline(always)]
    pub(crate) fn sqr(self) -> Self {
        let p = two_prod(self.hi, self.hi);
        quick_two_sum(p.hi, p.lo + 2.0 * self.hi * self.lo)
    }

    #[inline]
    pub(crate) fn div(self, rhs: Self) -> Self {
        let q1 = self.hi / rhs.hi;
        let r1 = self.sub(rhs.mul_f64(q1));
        let q2 = r1.hi / rhs.hi;
        let r2 = r1.sub(rhs.mul_f64(q2));
        let q3 = r2.hi / rhs.hi;
        quick_two_sum(q1, q2).add_f64(q3)
    }
}

/// Error-free sum of `a` and `b` assuming `|a| >= |b|`.
#[inline(always)]
pub(crate) fn quick_two_sum(a: f64, b: f64) -> Dd {
    let s = a + b;
    let e = b - (s - a);
    Dd::new(s, e)
}

/// Unconditional error-free sum of `a` and `b` (Knuth).
#[inline(always)]
pub(crate) fn two_sum(a: f64, b: f64) -> Dd {
    let s = a + b;
    let v = s - a;
    let e = (a - (s - v)) + (b - v);
    Dd::new(s, e)
}

#[inline(always)]
fn split(a: f64) -> (f64, f64) {
    let c = SPLIT * a;
    let abig = c - a;
    let hi = c - abig;
    let lo = a - hi;
    (hi, lo)
}

/// Error-free product of `a` and `b` via Dekker/Veltkamp splitting (no FMA required).
#[inline(always)]
pub(crate) fn two_prod(a: f64, b: f64) -> Dd {
    let p = a * b;
    let (ahi, alo) = split(a);
    let (bhi, blo) = split(b);
    let err = ((ahi * bhi - p) + ahi * blo + alo * bhi) + alo * blo;
    Dd::new(p, err)
}

/// Evaluates `sum_{k} dd_coeffs[k] * u^k + u^(dd_coeffs.len()) * sum_{j} tail[j] * u^j`
/// using `f64` Horner for the low-weight tail and double-double Horner for the leading terms.
#[inline]
pub(crate) fn eval_mixed_poly(u: f64, dd_coeffs: &[Dd], tail: &[f64]) -> Dd {
    let mut p = 0.0;
    for &c in tail.iter().rev() {
        p = p * u + c;
    }
    let mut acc = Dd::from_f64(p);
    for &c in dd_coeffs.iter().rev() {
        acc = acc.mul_f64(u).add(c);
    }
    acc
}
