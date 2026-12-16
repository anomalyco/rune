//! Cross-platform decimal representation, rounding, scaling, and CLDR plural-operand helpers.
//!
//! Preserves sign, explicit leading integer zeros, exact scale, and trailing fractional zeros
//! across native, WASI, and browser `wasm32-unknown-unknown` targets without `fixed_decimal`
//! or `ryu`.

#![forbid(unsafe_code)]

use core::fmt;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use core::fmt::Write as _;
use core::str::FromStr;

/// Maximum exponent magnitude accepted when parsing scientific-notation decimals, bounding output
/// string allocation against pathological inputs.
const MAX_DECIMAL_EXPONENT: i32 = 1000;

/// Sign carried by a [`Decimal`] when formatted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Sign {
    /// No explicit sign (implicitly non-negative, e.g. `"1729"`).
    #[default]
    None,
    /// Explicit negative sign (e.g. `"-1729"` or `"-0"`).
    Negative,
    /// Explicit positive sign (e.g. `"+1729"`).
    Positive,
}

/// Precision mode accepted by [`Decimal::try_from_f64`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatPrecision {
    /// Shortest fixed-point decimal string that round-trips back to the original `f64` using Rust
    /// stdlib's `f64::Display` formatter (Dragonbox/Grisu, never scientific notation).
    RoundTrip,
}

/// Error returned when parsing a string or converting a non-finite float into a [`Decimal`] fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecimalParseError;

impl fmt::Display for DecimalParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid decimal syntax")
    }
}

impl std::error::Error for DecimalParseError {}

#[derive(Clone, Copy)]
enum RoundMode {
    HalfExpand,
    Trunc,
    Ceil,
    Floor,
}

/// A decimal number preserving sign, explicit leading integer zeros, exact scale, and trailing
/// fractional zeros across all targets (native, WASI, and browser WebAssembly).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Decimal {
    text: Box<str>,
    fraction_digits: u32,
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
    /// Explicit upper bound on integer or fractional digit count produced by
    /// [`Self::multiply_pow10`] and [`Self::checked_multiply_pow10`] (128 Ki digits — holds four
    /// consecutive `i16::MIN` shifts exactly without unbounded allocation).
    pub const MAX_SCALE: u32 = 131_072;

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

    /// Converts a finite `f64` into a [`Decimal`] using `precision`. Returns `Err` for `NaN` and
    /// infinities.
    pub fn try_from_f64(n: f64, precision: FloatPrecision) -> Result<Self, DecimalParseError> {
        match precision {
            FloatPrecision::RoundTrip => Self::try_from_f64_round_trip(n),
        }
    }

    /// Converts a finite `f64` into its shortest round-trip [`Decimal`] using Rust stdlib's
    /// `f64::Display` formatting (Dragonbox/Grisu, fixed-point without scientific notation).
    ///
    /// Preserves `-0` and always parses back to the identical `f64` bit pattern; halfway
    /// shortest-representation tie-breaking follows Rust's stdlib formatter rather than `ryu`.
    /// Returns `Err` for `NaN` and infinities.
    pub fn try_from_f64_round_trip(n: f64) -> Result<Self, DecimalParseError> {
        if !n.is_finite() {
            return Err(DecimalParseError);
        }
        let sign = if n.is_sign_negative() { Sign::Negative } else { Sign::None };
        let shortest = n.abs().to_string();
        let (int_part, frac_part) = shortest.split_once('.').unwrap_or((&shortest, ""));
        build_decimal(sign, int_part, frac_part)
    }

    /// Returns the explicit [`Sign`] carried by this decimal.
    pub fn sign(&self) -> Sign {
        match self.text.as_bytes().first() {
            Some(b'-') => Sign::Negative,
            Some(b'+') => Sign::Positive,
            _ => Sign::None,
        }
    }

    /// Replaces this decimal's explicit [`Sign`], leaving all digits and trailing zeros unchanged.
    pub fn set_sign(&mut self, sign: Sign) {
        let (_, unsigned) = self.split_sign();
        let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        if let Ok(next) = build_decimal(sign, int_part, frac_part) {
            *self = next;
        }
    }

    /// Returns a copy of this decimal with [`Sign::None`] (preserving all digits and scale).
    pub fn absolute(&self) -> Self {
        let (_, unsigned) = self.split_sign();
        let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        build_decimal(Sign::None, int_part, frac_part).unwrap_or_else(|_| self.clone())
    }

    /// Rounds this decimal half away from zero at decimal magnitude `10^position` (alias for
    /// [`Self::round_half_expand`]).
    pub fn round(&mut self, position: i16) {
        self.round_with_mode(position, RoundMode::HalfExpand);
    }

    /// Rounds this decimal half away from zero at decimal magnitude `10^position` (for example,
    /// `position = -2` keeps at most two fractional digits; `position = 1` rounds to tens),
    /// preserving sign.
    pub fn round_half_expand(&mut self, position: i16) {
        self.round_with_mode(position, RoundMode::HalfExpand);
    }

    /// Rounds this decimal toward zero at decimal magnitude `10^position`, preserving sign.
    pub fn trunc(&mut self, position: i16) {
        self.round_with_mode(position, RoundMode::Trunc);
    }

    /// Rounds this decimal toward `+∞` at decimal magnitude `10^position`, preserving sign.
    pub fn ceil(&mut self, position: i16) {
        self.round_with_mode(position, RoundMode::Ceil);
    }

    /// Rounds this decimal toward `-∞` at decimal magnitude `10^position`, preserving sign.
    pub fn floor(&mut self, position: i16) {
        self.round_with_mode(position, RoundMode::Floor);
    }

    fn round_with_mode(&mut self, position: i16, mode: RoundMode) {
        let sign = self.sign();
        let (_, unsigned) = self.split_sign();
        let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let is_neg = sign == Sign::Negative;

        if position <= 0 {
            let keep = usize::try_from(-i32::from(position)).unwrap_or(0);
            if frac_part.len() <= keep {
                return;
            }
            let discarded = &frac_part[keep..];
            let first_disc = discarded.as_bytes()[0];
            let any_nonzero = discarded.bytes().any(|b| b != b'0');
            let round_up = should_increment(mode, is_neg, first_disc, any_nonzero);
            let mut digits: Vec<u8> = int_part
                .bytes()
                .chain(frac_part.bytes().take(keep))
                .collect();
            if round_up {
                increment_ascii_digits(&mut digits);
            }
            let point = digits.len() - keep;
            if let Ok(text) = core::str::from_utf8(&digits)
                && let Ok(next) = build_decimal(sign, &text[..point], &text[point..])
            {
                *self = next;
            }
            return;
        }

        let drop_int = usize::from(position as u16);
        let frac_nonzero = frac_part.bytes().any(|b| b != b'0');
        let (keep_int, first_disc, any_nonzero) = if int_part.len() < drop_int {
            (0usize, b'0', frac_nonzero || int_part.bytes().any(|b| b != b'0'))
        } else {
            let ki = int_part.len() - drop_int;
            let disc_int = &int_part[ki..];
            (ki, disc_int.as_bytes()[0], frac_nonzero || disc_int.bytes().any(|b| b != b'0'))
        };
        let round_up = should_increment(mode, is_neg, first_disc, any_nonzero);
        let mut digits: Vec<u8> = int_part.bytes().take(keep_int).collect();
        if round_up {
            if digits.is_empty() {
                digits.push(b'1');
            } else {
                increment_ascii_digits(&mut digits);
            }
        }
        if digits.is_empty() {
            if let Ok(next) = build_decimal(sign, "0", "") {
                *self = next;
            }
            return;
        }
        digits.resize(digits.len() + drop_int, b'0');
        if let Ok(text) = core::str::from_utf8(&digits)
            && let Ok(next) = build_decimal(sign, text, "")
        {
            *self = next;
        }
    }

    /// Drops trailing fractional zeros (and the decimal point when none remain), leaving sign,
    /// integer digits, and explicit leading integer zeros intact.
    pub fn trim_end(&mut self) {
        if self.fraction_digits == 0 {
            return;
        }
        let sign = self.sign();
        let (_, unsigned) = self.split_sign();
        let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let trimmed = frac_part.trim_end_matches('0');
        if trimmed.len() != frac_part.len()
            && let Ok(next) = build_decimal(sign, int_part, trimmed)
        {
            *self = next;
        }
    }

    /// Multiplies this decimal by `10^delta` (shifting the decimal point right for positive
    /// `delta` and left for negative `delta`), preserving sign and significant fractional zeros.
    ///
    /// Uses `i32` scale arithmetic (`fraction_digits: u32`) so repeated `multiply_pow10(i16::MIN)`
    /// or `multiply_pow10(i16::MAX)` calls never silently overflow a `u16` at 65,535 digits.
    /// Shifts whose resulting integer or fractional digit count would exceed [`Self::MAX_SCALE`] are
    /// explicitly clamped to [`Self::MAX_SCALE`] digits. Use [`Self::checked_multiply_pow10`] to reject
    /// out-of-range shifts without mutating `self`.
    pub fn multiply_pow10(&mut self, delta: i16) {
        if delta == 0 {
            return;
        }
        let max = Self::MAX_SCALE as usize;
        let (_, unsigned) = self.split_sign();
        let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let delta_i32 = i32::from(delta);
        let clamped = if delta_i32 > 0 {
            let shift = delta_i32 as usize;
            let new_int_len = int_part.len().saturating_add(shift);
            if new_int_len > max {
                (max.saturating_sub(int_part.len())) as i32
            } else {
                delta_i32
            }
        } else {
            let shift = (-delta_i32) as usize;
            let new_frac_len = frac_part.len().saturating_add(shift);
            if new_frac_len > max {
                -((max.saturating_sub(frac_part.len())) as i32)
            } else {
                delta_i32
            }
        };
        let _ = self.apply_pow10(clamped);
    }

    /// Multiplies this decimal by `10^delta` using `i32` shift width, returning `false` without
    /// mutating `self` if the resulting integer or fractional digit count would exceed
    /// [`Self::MAX_SCALE`].
    pub fn checked_multiply_pow10(&mut self, delta: i32) -> bool {
        let max = Self::MAX_SCALE as usize;
        let (_, unsigned) = self.split_sign();
        let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        if delta > 0 {
            let shift = delta as usize;
            let Some(new_int_len) = int_part.len().checked_add(shift) else {
                return false;
            };
            if new_int_len > max {
                return false;
            }
        } else if delta < 0 {
            let shift = usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX);
            let Some(new_frac_len) = frac_part.len().checked_add(shift) else {
                return false;
            };
            if new_frac_len > max {
                return false;
            }
        }
        self.apply_pow10(delta)
    }

    fn apply_pow10(&mut self, delta: i32) -> bool {
        if delta == 0 {
            return true;
        }
        let sign = self.sign();
        let (_, unsigned) = self.split_sign();
        let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let next = if delta > 0 {
            let shift = delta as usize;
            if shift < frac_part.len() {
                let mut combined = String::with_capacity(int_part.len() + shift);
                combined.push_str(int_part);
                combined.push_str(&frac_part[..shift]);
                let new_int = if int_part == "0" {
                    trim_leading_zeros(&combined)
                } else {
                    &combined
                };
                build_decimal(sign, new_int, &frac_part[shift..])
            } else {
                let pad = shift - frac_part.len();
                let mut combined = String::with_capacity(int_part.len() + frac_part.len() + pad);
                combined.push_str(int_part);
                combined.push_str(frac_part);
                for _ in 0..pad {
                    combined.push('0');
                }
                let new_int = if int_part == "0" {
                    trim_leading_zeros(&combined)
                } else {
                    &combined
                };
                build_decimal(sign, new_int, "")
            }
        } else {
            let shift = usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX);
            if shift < int_part.len() {
                let split = int_part.len() - shift;
                let mut new_frac = String::with_capacity(shift + frac_part.len());
                new_frac.push_str(&int_part[split..]);
                new_frac.push_str(frac_part);
                build_decimal(sign, &int_part[..split], &new_frac)
            } else {
                let pad = shift - int_part.len();
                let mut new_frac = String::with_capacity(pad + int_part.len() + frac_part.len());
                for _ in 0..pad {
                    new_frac.push('0');
                }
                new_frac.push_str(int_part);
                new_frac.push_str(frac_part);
                build_decimal(sign, "0", &new_frac)
            }
        };
        match next {
            Ok(updated) => {
                *self = updated;
                true
            }
            Err(_) => false,
        }
    }

    /// Returns `true` if every digit in this decimal is zero.
    pub fn is_zero(&self) -> bool {
        self.text
            .bytes()
            .all(|b| matches!(b, b'0' | b'.' | b'-' | b'+'))
    }

    /// Returns the base-10 magnitude of the most significant nonzero digit, or `0` when zero
    /// (e.g. `"012.340"` -> `1`, `"0.0050"` -> `-3`, `"500"` -> `2`), saturating to `i16`.
    pub fn nonzero_magnitude_start(&self) -> i16 {
        let (_, unsigned) = self.split_sign();
        let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        if let Some(idx) = int_part.bytes().position(|b| b != b'0') {
            let mag = (int_part.len() - 1 - idx) as i64;
            return mag.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        }
        if let Some(idx) = frac_part.bytes().position(|b| b != b'0') {
            let mag = -((idx + 1) as i64);
            return mag.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        }
        0
    }

    /// Returns the base-10 magnitude of the least significant nonzero digit, or `0` when zero
    /// (e.g. `"012.340"` -> `-2`, `"0.0050"` -> `-3`, `"500"` -> `2`), saturating to `i16`.
    pub fn nonzero_magnitude_end(&self) -> i16 {
        let (_, unsigned) = self.split_sign();
        let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        if let Some(idx) = frac_part.bytes().rposition(|b| b != b'0') {
            let mag = -((idx + 1) as i64);
            return mag.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        }
        if let Some(idx) = int_part.bytes().rposition(|b| b != b'0') {
            let mag = (int_part.len() - 1 - idx) as i64;
            return mag.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        }
        0
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn fraction_digits(&self) -> u32 {
        self.fraction_digits
    }

    pub(crate) fn split_sign(&self) -> (Option<char>, &str) {
        if let Some(rest) = self.text.strip_prefix('-') {
            (Some('-'), rest)
        } else if let Some(rest) = self.text.strip_prefix('+') {
            (Some('+'), rest)
        } else {
            (None, &self.text)
        }
    }
}

fn should_increment(mode: RoundMode, is_neg: bool, first_disc: u8, any_nonzero: bool) -> bool {
    match mode {
        RoundMode::HalfExpand => first_disc >= b'5',
        RoundMode::Trunc => false,
        RoundMode::Ceil => any_nonzero && !is_neg,
        RoundMode::Floor => any_nonzero && is_neg,
    }
}

fn increment_ascii_digits(digits: &mut Vec<u8>) {
    for d in digits.iter_mut().rev() {
        if *d == b'9' {
            *d = b'0';
        } else {
            *d += 1;
            return;
        }
    }
    digits.insert(0, b'1');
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
        b'-' => (Sign::Negative, &input[1..]),
        b'+' => (Sign::Positive, &input[1..]),
        _ => (Sign::None, input),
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

    // All-zero mantissas ignore the exponent (`"-0e-5"` -> `"-0"`), and non-zero mantissas shift
    // significant digits without superfluous trailing zeros (`"-9000E-10"` -> `"-0.0000009"`,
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
    sign: Sign,
    int_part: &str,
    frac_part: &str,
) -> Result<Decimal, DecimalParseError> {
    let fraction_digits = u32::try_from(frac_part.len()).map_err(|_| DecimalParseError)?;
    let sign_char = match sign {
        Sign::None => None,
        Sign::Negative => Some('-'),
        Sign::Positive => Some('+'),
    };
    let extra = if frac_part.is_empty() { 0 } else { 1 + frac_part.len() };
    let mut out = String::with_capacity(usize::from(sign_char.is_some()) + int_part.len() + extra);
    if let Some(ch) = sign_char {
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
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn reduce_decimal_for_plural(unsigned: &str) -> (f64, u8) {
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
    let _ = write!(buf, "{red_int}.{red_frac}");
    (
        buf.parse::<f64>().unwrap_or(red_int as f64),
        red_frac.len() as u8,
    )
}

// Deterministic CLDR root (`und`) number formatting fallback used by browser `wasm32`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn format_root_parts(sign: Option<char>, int_part: &str, frac_part: &str) -> String {
    let commas = int_part.len().saturating_sub(1) / 3;
    let frac_extra = if frac_part.is_empty() { 0 } else { 1 + frac_part.len() };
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn format_root_integer(n: i64) -> String {
    format_root_decimal(&Decimal::from(n))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn format_root_decimal(value: &Decimal) -> String {
    let (sign, unsigned) = value.split_sign();
    let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    format_root_parts(sign, int_part, frac_part)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn format_root_f64(n: f64, max_fraction: u8) -> String {
    let Ok(mut value) = Decimal::try_from_f64_round_trip(n) else {
        return format!("{n}");
    };
    value.round_half_expand(-i16::from(max_fraction));
    value.trim_end();
    format_root_decimal(&value)
}