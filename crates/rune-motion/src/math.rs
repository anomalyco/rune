//! Deterministic `exp`, `sin` and `cos`.
//!
//! Built only from IEEE-754 operations (`+ − × /`, `round`, and fused multiply-add where the
//! target has it), so the same inputs give bit-identical outputs on every machine of the same
//! kind: Apple silicon, aarch64 Linux and x86-64 with FMA (x86-64-v3) agree with each other;
//! x86-64 without FMA takes an equally accurate non-fused path. Platform `libm`s differ in the
//! last bits, which makes golden motion traces flaky across CI hosts (research 06 §1.7). These
//! are also several times faster than libm for the ranges a spring needs: polynomials are
//! evaluated with Estrin's scheme so a frame's lanes overlap in the pipeline.

#[cfg(any(target_arch = "aarch64", target_feature = "fma"))]
const FUSED: bool = true;
#[cfg(not(any(target_arch = "aarch64", target_feature = "fma")))]
const FUSED: bool = false;

/// `a·b + c`, fused (one rounding) where the hardware has it.
#[inline(always)]
fn fma(a: f32, b: f32, c: f32) -> f32 {
    if FUSED { a.mul_add(b, c) } else { a * b + c }
}

const LOG2_E: f32 = core::f32::consts::LOG2_E;
// fdlibm's split of ln 2: the high part has zero low bits so `k · LN2_HI` is exact for |k| < 2^12.
const LN2_HI: f32 = 6.931_457_5e-1;
const LN2_LO: f32 = 1.428_606_8e-6;

/// `e^x` with a relative error under 3e-7 for x in [−87, 88]. Below that it returns 0; above, ∞.
#[inline(always)]
pub fn exp(x: f32) -> f32 {
    let xc = x.clamp(-87.0, 88.0);
    let k = (xc * LOG2_E).round();
    let r = fma(-k, LN2_LO, fma(-k, LN2_HI, xc));
    // e^r on |r| ≤ ln2/2, Taylor to degree 6 (truncation 1.2e-7), Estrin's scheme.
    let r2 = r * r;
    let a = 1.0 + r;
    let b = fma(r, 1.0 / 6.0, 0.5);
    let c = fma(r, 1.0 / 120.0, 1.0 / 24.0);
    let p = fma(r2, fma(r2, fma(r2, 1.0 / 720.0, c), b), a);
    let bits = ((k as i32 + 127) as u32) << 23;
    let y = p * f32::from_bits(bits);
    if x < -87.0 { 0.0 } else if x > 88.0 { f32::INFINITY } else { y }
}

/// `(sin x, cos x)` with an absolute error under 3e-7 for |x| < 1e5.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub fn sin_cos(x: f32) -> (f32, f32) {
    let (q, r) = reduce_pio2(x);
    let z = r * r;
    let z2 = z * z;
    // Taylor on |r| ≤ π/4: sin to degree 9 (error 2e-9), cos to degree 10 (error 1e-10).
    let s_hi = fma(z, 1.0 / 120.0, -1.0 / 6.0);
    let s_lo = fma(z, 1.0 / 362_880.0, -1.0 / 5040.0);
    let s = fma(r * z, fma(z2, s_lo, s_hi), r);
    let c_hi = fma(z, 1.0 / 24.0, -0.5);
    let c_mid = fma(z, -1.0 / 3_628_800.0, 1.0 / 40_320.0);
    let c_lo = fma(z, c_mid, -1.0 / 720.0);
    let c = fma(z, fma(z2, c_lo, c_hi), 1.0);
    // Quadrant fix-up without branches (the quadrant is unpredictable across lanes):
    // q0 (s, c)  q1 (c, −s)  q2 (−s, −c)  q3 (−c, s).
    let swap = q & 1 != 0;
    let (sb, cb) = if swap { (c, s) } else { (s, c) };
    let sin_sign = (q & 2) << 30;
    let cos_sign = (q.wrapping_add(1) & 2) << 30;
    (f32::from_bits(sb.to_bits() ^ sin_sign), f32::from_bits(cb.to_bits() ^ cos_sign))
}

/// `x = q·π/2 + r` with |r| ≤ π/4; returns the low bits of q and r.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[allow(clippy::approx_constant)]
fn reduce_pio2(x: f32) -> (u32, f32) {
    if !x.is_finite() {
        return (0, 0.0);
    }
    if x.abs() > 1e5 {
        return reduce_pio2_wide(x);
    }
    if FUSED {
        // Two-part Cody–Waite in f32; exact enough with fused steps for |q| < 2^20.
        const HI: f32 = 1.570_796_4; // f32 nearest π/2
        const LO: f32 = -4.371_139e-8; // π/2 − HI
        let q = (x * core::f32::consts::FRAC_2_PI).round();
        let r = fma(-q, LO, fma(-q, HI, x));
        (q as i32 as u32, r)
    } else {
        // No FMA: reduce in f64, where the products are exact enough for |x| ≤ 1e5.
        const PIO2_HI: f64 = 1.570_796_326_734_125_6;
        const PIO2_LO: f64 = 6.077_100_506_506_192e-11;
        let xd = f64::from(x);
        let q = (xd * core::f64::consts::FRAC_2_PI).round();
        let r = ((xd - q * PIO2_HI) - q * PIO2_LO) as f32;
        (q as i64 as u32, r)
    }
}

/// Exact Payne–Hanek reduction for finite `|x| > 1e5`, keeping `sin_cos` deterministic and
/// phase-accurate through `f32::MAX`.
#[cold]
#[inline(never)]
fn reduce_pio2_wide(x: f32) -> (u32, f32) {
    // First 256 fractional bits of 2/π (big-endian).
    const INV_PIO2: [u64; 4] = [
        0xa2f9_836e_4e44_1529,
        0xfc27_57d1_f534_ddc0,
        0xdb62_9599_3c43_9041,
        0xfe51_63ab_debb_c561,
    ];
    // (π/2) · 2^-126, converting the signed 126-bit fractional remainder to radians.
    const FRAC_PI_2_SCALE: f64 = core::f64::consts::FRAC_PI_2 * f64::from_bits((1023_u64 - 126) << 52);

    let bits = x.to_bits();
    let neg = (bits >> 31) != 0;
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    debug_assert!(16 <= exp && exp <= 127);
    let mant = u128::from((bits & 0x007f_ffff) | 0x0080_0000);
    // |x| = mant · 2^scale; for |x| > 1e5, exp is in [16, 127] so scale is in [-7, 104].
    let scale = exp - 23;

    let mut prod = [0_u64; 6];
    let mut carry = 0_u128;
    for i in (0..4).rev() {
        let acc = mant * u128::from(INV_PIO2[i]) + carry;
        prod[i + 2] = acc as u64;
        carry = acc >> 64;
    }
    prod[1] = carry as u64;

    // Extract bits [rshift .. rshift + 128) so bits 127..=126 hold floor(|x| · 2/π) mod 4 and
    // bits 125..=0 hold 126 fractional bits. rshift = 130 - scale is in [26, 137].
    let rshift = (130 - scale) as u32;
    let idx = 5 - (rshift / 64) as usize;
    let bit_shift = rshift % 64;
    let low = (u128::from(prod[idx - 1]) << 64) | u128::from(prod[idx]);
    let hi = (u128::from(prod[idx - 3]) << 64) | u128::from(prod[idx - 2]);
    let window = if bit_shift == 0 { low } else { (low >> bit_shift) | (hi << (128 - bit_shift)) };

    let q_abs = (window.wrapping_add(1_u128 << 125) >> 126) as u32;
    let rem = ((window << 2) as i128) >> 2;
    let r_abs = ((rem as f64) * FRAC_PI_2_SCALE) as f32;
    if neg { (q_abs.wrapping_neg() & 3, -r_abs) } else { (q_abs & 3, r_abs) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_matches_std() {
        let mut x = -87.0f32;
        while x < 88.0 {
            let ours = exp(x) as f64;
            let theirs = (x as f64).exp();
            assert!(((ours - theirs) / theirs).abs() < 4e-7, "exp({x}) = {ours}, std {theirs}");
            x += 0.0137;
        }
        assert_eq!(exp(0.0), 1.0);
        assert_eq!(exp(-100.0), 0.0);
        assert_eq!(exp(100.0), f32::INFINITY);
    }

    #[test]
    fn sin_cos_match_std() {
        let mut x = -2000.0f32;
        while x < 2000.0 {
            let (s, c) = sin_cos(x);
            let xd = x as f64;
            assert!((s as f64 - xd.sin()).abs() < 4e-7, "sin({x}) {s} vs {}", xd.sin());
            assert!((c as f64 - xd.cos()).abs() < 4e-7, "cos({x}) {c} vs {}", xd.cos());
            x += 0.0731;
        }
    }
}
