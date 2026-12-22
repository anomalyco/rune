//! Single-pass SVG number and arc-flag cursor with bit-exact `f32` fast paths.

const MAX_FAST_SIG_DIGITS: u8 = 15;
const F32_POW10_MAX: usize = 10;
const F64_POW10_MAX: usize = 22;
const POW10_EXACT_LEN: usize = F64_POW10_MAX + 1;
const F64_TO_F32_LOW_MASK: u64 = 0x1FFF_FFFF;
const F64_TO_F32_HALF: u64 = 0x1000_0000;
// Strictly below `core::num::dec2flt::parse::parse_scientific`'s `0x10000` cap so huge
// explicit exponents defer to `str::parse::<f32>()` instead of diverging.
const MAX_EXP_BEFORE_MUL: i32 = 0x1000;

const _: () = assert!(F32_POW10_MAX <= F64_POW10_MAX);
const _: () = assert!(POW10_EXACT_LEN == 23);

/// Exact IEEE-754 binary64 powers of ten (`5^22 < 2^53 < 5^23`).
pub(super) static POW10_EXACT: [f64; POW10_EXACT_LEN] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// Scans contiguous ASCII digits starting at `*i`, accumulating up to `MAX_FAST_SIG_DIGITS`
/// significant digits (ignoring leading zeros) into `mantissa`. Returns total digits consumed.
#[inline]
fn scan_digits(b: &[u8], i: &mut usize, mantissa: &mut u64, sig: &mut u8) -> usize {
    let start = *i;
    while *i < b.len() {
        let d = b[*i].wrapping_sub(b'0');
        if d > 9 {
            break;
        }
        if *mantissa != 0 || d != 0 {
            if *sig < MAX_FAST_SIG_DIGITS {
                *mantissa = *mantissa * 10 + u64::from(d);
            }
            *sig = sig.saturating_add(1);
        }
        *i += 1;
    }
    *i - start
}

/// Scales a nonzero `<= 15`-digit mantissa (`1 <= mantissa < 10^15 < 2^53`) by `10^exp10` into the
/// bit-exact nearest IEEE-754 `f32`, or returns `None` to defer to `str::parse::<f32>()`.
///
/// For `|exp10| <= 22`, both `mantissa as f64` and `POW10_EXACT[|exp10|]` are exact, and
/// `mantissa * 10^exp10` lies strictly inside the normal `f32` range (`[1e-22, 1e37]`). Because a
/// single `f64` multiply or divide differs from the exact rational by at most `0.5 ULP_f64`, double
/// rounding on `d as f32` is only possible when the lower 29 significand bits of `d` sit at (or,
/// with a `±1 ULP_f64` safety margin, within `1` of) the exact `f32` midpoint `1 << 28`.
#[inline]
pub(super) fn scale_fast_f32(mantissa: u64, exp10: i32) -> Option<f32> {
    if exp10 == 0 {
        return Some(mantissa as f32);
    }
    let pow_idx = exp10.unsigned_abs() as usize;
    if mantissa < (1u64 << 24) && pow_idx <= F32_POW10_MAX {
        let p = POW10_EXACT[pow_idx] as f32;
        return Some(if exp10 > 0 { mantissa as f32 * p } else { mantissa as f32 / p });
    }
    if pow_idx <= F64_POW10_MAX {
        let p = POW10_EXACT[pow_idx];
        let d = if exp10 > 0 { mantissa as f64 * p } else { mantissa as f64 / p };
        if (d.to_bits() & F64_TO_F32_LOW_MASK).abs_diff(F64_TO_F32_HALF) > 1 {
            return Some(d as f32);
        }
    }
    None
}

/// Zero-alloc SVG number & arc-flag cursor handling compact SVG syntax (`-1.5.5`, `1e-3`, `01`).
pub(crate) struct NumCursor<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

impl<'a> NumCursor<'a> {
    pub(crate) fn new(s: &'a str) -> Self {
        Self {
            s,
            b: s.as_bytes(),
            i: 0,
        }
    }

    /// Returns the number of unread bytes remaining in the underlying slice.
    #[inline]
    pub(crate) fn remaining(&self) -> usize {
        self.b.len() - self.i
    }

    pub(crate) fn skip_sep(&mut self) {
        while self.i < self.b.len() && (self.b[self.i].is_ascii_whitespace() || self.b[self.i] == b',') {
            self.i += 1;
        }
    }

    pub(crate) fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    pub(crate) fn bump(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.i += 1;
        Some(c)
    }

    pub(crate) fn next_flag(&mut self) -> Option<bool> {
        self.skip_sep();
        match self.peek()? {
            b'0' => {
                self.i += 1;
                Some(false)
            }
            b'1' => {
                self.i += 1;
                Some(true)
            }
            _ => None,
        }
    }

    pub(crate) fn next_f32(&mut self) -> Option<f32> {
        self.skip_sep();
        let start = self.i;
        let b = self.b;
        let mut i = start;
        if i >= b.len() {
            return None;
        }
        let neg = b[i] == b'-';
        if neg || b[i] == b'+' {
            i += 1;
        }
        let mut mantissa = 0u64;
        let mut sig = 0u8;
        let int_len = scan_digits(b, &mut i, &mut mantissa, &mut sig);
        let frac_len = if i < b.len() && b[i] == b'.' {
            i += 1;
            scan_digits(b, &mut i, &mut mantissa, &mut sig)
        } else {
            0
        };
        if int_len == 0 && frac_len == 0 {
            return None;
        }
        let mut exp_val = 0i32;
        let mut exp_neg = false;
        let mut exp_overflow = false;
        if i < b.len() && matches!(b[i], b'e' | b'E') {
            let mut j = i + 1;
            let mut e_neg = false;
            if j < b.len() && matches!(b[j], b'-' | b'+') {
                e_neg = b[j] == b'-';
                j += 1;
            }
            let dstart = j;
            while j < b.len() {
                let d = b[j].wrapping_sub(b'0');
                if d > 9 {
                    break;
                }
                if exp_val < MAX_EXP_BEFORE_MUL {
                    exp_val = exp_val * 10 + i32::from(d);
                } else {
                    exp_overflow = true;
                }
                j += 1;
            }
            if j > dstart {
                i = j;
                exp_neg = e_neg;
            }
        }
        if mantissa == 0 {
            self.i = i;
            return Some(if neg { -0.0 } else { 0.0 });
        }
        if sig <= MAX_FAST_SIG_DIGITS && !exp_overflow {
            let signed_exp = if exp_neg { -exp_val } else { exp_val };
            if let Some(mag) = i32::try_from(frac_len)
                .ok()
                .and_then(|f| signed_exp.checked_sub(f))
                .and_then(|e| scale_fast_f32(mantissa, e))
            {
                self.i = i;
                return Some(if neg { -mag } else { mag });
            }
        }
        let v: f32 = self.s[start..i].parse().ok()?;
        if !v.is_finite() {
            return None;
        }
        self.i = i;
        Some(v)
    }
}
