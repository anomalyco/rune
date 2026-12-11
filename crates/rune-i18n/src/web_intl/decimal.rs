//! Lightweight decimal representation, CLDR plural-operand compression, and deterministic CLDR
//! root (`und`) number formatting for browser `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

use core::fmt::{self, Write as _};
use core::str::FromStr;

/// Maximum exponent magnitude accepted when parsing scientific-notation decimals, bounding output
/// string allocation against pathological inputs.
const MAX_DECIMAL_EXPONENT: i32 = 1000;

/// Error returned when parsing a string into a [`Decimal`] fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecimalParseError;

impl fmt::Display for DecimalParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid decimal syntax")
    }
}

impl std::error::Error for DecimalParseError {}

/// A decimal number preserving sign, explicit leading integer zeros, exact scale, and trailing
/// fractional zeros on browser `wasm32-unknown-unknown` targets (lightweight counterpart to
/// `fixed_decimal::Decimal`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Decimal {
    text: Box<str>,
    fraction_digits: u16,
}

impl Default for Decimal {
    fn default() -> Self {
        Self::from(0i32)
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl Decimal {
    /// Parses a decimal string (`"-1234.50"`, `"001.20"`, `"1.0"`, `"-9000E-10"`, `".5"`),
    /// preserving sign, explicit leading integer zeros, and trailing fractional zeros.
    pub fn try_from_str(s: &str) -> Result<Self, DecimalParseError> {
        parse_decimal_str(s)
    }

    /// Parses UTF-8 decimal bytes into a [`Decimal`].
    pub fn try_from_utf8(input: &[u8]) -> Result<Self, DecimalParseError> {
        let s = core::str::from_utf8(input).map_err(|_| DecimalParseError)?;
        parse_decimal_str(s)
    }

    /// Returns `true` if every digit in this decimal is zero.
    pub fn is_zero(&self) -> bool {
        self.text
            .bytes()
            .all(|b| matches!(b, b'0' | b'.' | b'-' | b'+'))
    }

    pub(super) fn as_str(&self) -> &str {
        &self.text
    }

    pub(super) fn fraction_digits(&self) -> u16 {
        self.fraction_digits
    }

    pub(super) fn split_sign(&self) -> (Option<char>, &str) {
        if let Some(rest) = self.text.strip_prefix('-') {
            (Some('-'), rest)
        } else if let Some(rest) = self.text.strip_prefix('+') {
            (Some('+'), rest)
        } else {
            (None, &self.text)
        }
    }
}

impl FromStr for Decimal {
    type Err = DecimalParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from_str(s)
    }
}

macro_rules! impl_decimal_from_int {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl From<$ty> for Decimal {
                fn from(value: $ty) -> Self {
                    Self {
                        text: value.to_string().into_boxed_str(),
                        fraction_digits: 0,
                    }
                }
            }
        )+
    };
}

impl_decimal_from_int!(
    i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, i128, u128
);

fn parse_decimal_str(input: &str) -> Result<Decimal, DecimalParseError> {
    if input.is_empty() {
        return Err(DecimalParseError);
    }
    let (sign, rest) = match input.as_bytes()[0] {
        b'-' => (Some('-'), &input[1..]),
        b'+' => (Some('+'), &input[1..]),
        _ => (None, input),
    };
    if rest.is_empty() {
        return Err(DecimalParseError);
    }

    let (mantissa, exp) = match rest.find(['e', 'E']) {
        Some(idx) => (&rest[..idx], Some(parse_exponent(&rest[idx + 1..])?)),
        None => (rest, None),
    };
    if mantissa.is_empty() {
        return Err(DecimalParseError);
    }

    let (int_raw, frac_raw) = match mantissa.split_once('.') {
        Some((int_part, frac_part)) => {
            if frac_part.is_empty() || frac_part.contains('.') {
                return Err(DecimalParseError);
            }
            (int_part, frac_part)
        }
        None => (mantissa, ""),
    };

    if !int_raw.bytes().all(|b| b.is_ascii_digit())
        || !frac_raw.bytes().all(|b| b.is_ascii_digit())
        || (int_raw.is_empty() && frac_raw.is_empty())
    {
        return Err(DecimalParseError);
    }

    let int_or_zero = if int_raw.is_empty() { "0" } else { int_raw };
    let Some(exp) = exp.filter(|&e| e != 0) else {
        // Preserve explicit leading integer zeros (`"001.20"`, `"000"`, `"007"`).
        return build_decimal(sign, int_or_zero, frac_raw);
    };

    // Match `fixed_decimal::Decimal` on scientific notation: all-zero mantissas ignore the
    // exponent (`"-0e-5"` -> `"-0"`), and non-zero mantissas shift their significant digits
    // without carrying superfluous trailing zeros (`"-9000E-10"` -> `"-0.0000009"`,
    // `"100e-2"` -> `"1"`).
    let mut digits = String::with_capacity(int_raw.len() + frac_raw.len());
    digits.push_str(int_raw);
    digits.push_str(frac_raw);
    let Some(first_nz) = digits.bytes().position(|b| b != b'0') else {
        return build_decimal(sign, int_or_zero, frac_raw);
    };
    let last_nz = digits.bytes().rposition(|b| b != b'0').unwrap_or(first_nz);
    let sig = &digits[first_nz..=last_nz];

    let int_len = i32::try_from(int_raw.len()).map_err(|_| DecimalParseError)?;
    let first_nz_i32 = i32::try_from(first_nz).map_err(|_| DecimalParseError)?;
    let mag = int_len
        .checked_sub(1)
        .and_then(|v| v.checked_sub(first_nz_i32))
        .and_then(|v| v.checked_add(exp))
        .ok_or(DecimalParseError)?;
    let sig_len = i32::try_from(sig.len()).map_err(|_| DecimalParseError)?;
    let low = mag.checked_sub(sig_len - 1).ok_or(DecimalParseError)?;

    if low >= 0 {
        let pad = usize::try_from(low).map_err(|_| DecimalParseError)?;
        let mut int_out = String::with_capacity(sig.len() + pad);
        int_out.push_str(sig);
        for _ in 0..pad {
            int_out.push('0');
        }
        build_decimal(sign, &int_out, "")
    } else if mag < 0 {
        let pad = mag
            .checked_neg()
            .and_then(|v| v.checked_sub(1))
            .and_then(|v| usize::try_from(v).ok())
            .ok_or(DecimalParseError)?;
        let mut frac_out = String::with_capacity(pad + sig.len());
        for _ in 0..pad {
            frac_out.push('0');
        }
        frac_out.push_str(sig);
        build_decimal(sign, "0", &frac_out)
    } else {
        let split = usize::try_from(mag + 1).map_err(|_| DecimalParseError)?;
        build_decimal(sign, &sig[..split], &sig[split..])
    }
}

fn build_decimal(
    sign: Option<char>,
    int_part: &str,
    frac_part: &str,
) -> Result<Decimal, DecimalParseError> {
    let fraction_digits = u16::try_from(frac_part.len()).map_err(|_| DecimalParseError)?;
    let extra = if frac_part.is_empty() {
        0
    } else {
        1 + frac_part.len()
    };
    let mut out = String::with_capacity(usize::from(sign.is_some()) + int_part.len() + extra);
    if let Some(ch) = sign {
        out.push(ch);
    }
    out.push_str(int_part);
    if !frac_part.is_empty() {
        out.push('.');
        out.push_str(frac_part);
    }
    Ok(Decimal {
        text: out.into_boxed_str(),
        fraction_digits,
    })
}

fn parse_exponent(s: &str) -> Result<i32, DecimalParseError> {
    if s.is_empty() {
        return Err(DecimalParseError);
    }
    let (neg, digits) = match s.as_bytes()[0] {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DecimalParseError);
    }
    let mut val = 0i32;
    for b in digits.bytes() {
        val = val.saturating_mul(10).saturating_add(i32::from(b - b'0'));
        if val > MAX_DECIMAL_EXPONENT {
            return Err(DecimalParseError);
        }
    }
    Ok(if neg { -val } else { val })
}

fn trim_leading_zeros(digits: &str) -> &str {
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() { "0" } else { trimmed }
}

/// Compresses an unsigned decimal into a CLDR-equivalent `(value, fraction_digits)` pair with at
/// most 12 significant decimal digits (100% exact in IEEE-754 `f64`), preserving `i % 1_000_000`
/// (integers), `i % 1_000` (decimals), `v` (`0`, `1`, `2`, `>= 3`), `w > 0`, `t % 100`, `f % 100`,
/// and trailing-zero presence.
pub(super) fn reduce_decimal_for_plural(unsigned: &str) -> (f64, u8) {
    let (raw_int, raw_frac) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let int_sig = trim_leading_zeros(raw_int);

    if raw_frac.is_empty() {
        let val = if int_sig.len() <= 7 {
            int_sig.parse::<u64>().unwrap_or(0) as f64
        } else {
            let tail = &int_sig[int_sig.len() - 6..];
            (1_000_000 + tail.parse::<u64>().unwrap_or(0)) as f64
        };
        return (val, 0);
    }

    if int_sig.len() + raw_frac.len() <= 12 {
        let mut exact = String::with_capacity(int_sig.len() + 1 + raw_frac.len());
        exact.push_str(int_sig);
        exact.push('.');
        exact.push_str(raw_frac);
        return (exact.parse::<f64>().unwrap_or(0.0), raw_frac.len() as u8);
    }

    let red_int = if int_sig.len() <= 4 {
        int_sig.parse::<u64>().unwrap_or(0)
    } else {
        let tail = &int_sig[int_sig.len() - 3..];
        1_000 + tail.parse::<u64>().unwrap_or(0)
    };

    let no_trailing = raw_frac.trim_end_matches('0');
    let trailing_zeros = raw_frac.len() - no_trailing.len();
    let mut red_frac = String::with_capacity(5);
    if no_trailing.is_empty() {
        for _ in 0..raw_frac.len().min(3) {
            red_frac.push('0');
        }
    } else {
        if no_trailing.len() <= 3 {
            red_frac.push_str(no_trailing);
        } else {
            red_frac.push('0');
            red_frac.push_str(&no_trailing[no_trailing.len() - 2..]);
        }
        for _ in 0..trailing_zeros.min(2) {
            red_frac.push('0');
        }
    }

    let mut buf = String::with_capacity(12);
    write!(buf, "{red_int}.{red_frac}").ok();
    (
        buf.parse::<f64>().unwrap_or(red_int as f64),
        red_frac.len() as u8,
    )
}

// Deterministic CLDR root (`und`) number formatting: ASCII digits with `,` grouping and `.` decimal.
fn push_grouped_ascii(out: &mut String, digits: &str) {
    let len = digits.len();
    if len <= 3 {
        out.push_str(digits);
        return;
    }
    let first = match len % 3 {
        0 => 3,
        rem => rem,
    };
    out.push_str(&digits[..first]);
    let mut pos = first;
    while pos < len {
        out.push(',');
        out.push_str(&digits[pos..pos + 3]);
        pos += 3;
    }
}

fn format_root_parts(sign: Option<char>, int_part: &str, frac_part: &str) -> String {
    let commas = int_part.len().saturating_sub(1) / 3;
    let frac_extra = if frac_part.is_empty() {
        0
    } else {
        1 + frac_part.len()
    };
    let mut out =
        String::with_capacity(usize::from(sign.is_some()) + int_part.len() + commas + frac_extra);
    if let Some(ch) = sign {
        out.push(ch);
    }
    push_grouped_ascii(&mut out, int_part);
    if !frac_part.is_empty() {
        out.push('.');
        out.push_str(frac_part);
    }
    out
}

pub(super) fn format_root_integer(n: i64) -> String {
    let sign = (n < 0).then_some('-');
    let digits = n.unsigned_abs().to_string();
    format_root_parts(sign, &digits, "")
}

pub(super) fn format_root_decimal(value: &Decimal) -> String {
    let (sign, unsigned) = value.split_sign();
    let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    format_root_parts(sign, int_part, frac_part)
}

pub(super) fn format_root_f64(n: f64, max_fraction: u8) -> String {
    if !n.is_finite() {
        return format!("{n}");
    }
    let sign = n.is_sign_negative().then_some('-');
    let shortest = n.abs().to_string();
    let (whole, frac) = shortest.split_once('.').unwrap_or((&shortest, ""));
    let keep = frac.len().min(usize::from(max_fraction));
    let mut digits: Vec<u8> = whole
        .bytes()
        .chain(frac.bytes().take(keep))
        .map(|b| b - b'0')
        .collect();
    if frac.as_bytes().get(keep).is_some_and(|&b| b >= b'5') {
        let mut carry = true;
        for d in digits.iter_mut().rev() {
            if *d == 9 {
                *d = 0;
            } else {
                *d += 1;
                carry = false;
                break;
            }
        }
        if carry {
            digits.insert(0, 1);
        }
    }
    let point = digits.len() - keep;
    let text: String = digits.iter().map(|&d| char::from(b'0' + d)).collect();
    let (int_part, frac_part) = text.split_at(point);
    format_root_parts(sign, int_part, frac_part.trim_end_matches('0'))
}
