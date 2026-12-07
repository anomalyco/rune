//! Exact fixed-point decimal codec ([`FixedDecimalCodec`]) backed by scaled `i128` integers.

use std::ops::RangeInclusive;

use super::codec::{CodecDraft, NumberFieldCodec};
use super::spec::{
    is_decimal_separator, is_single_separator, normalize_zero, sanitize_alternate_decimal_separator,
    sanitize_decimal_separator, sanitize_opt_separator,
};

/// Maximum fractional decimal scale supported by [`FixedDecimalCodec`] (`10^18` fits in `i128`
/// alongside ~20 integer digits).
const MAX_FIXED_SCALE: u8 = 18;

enum AsciiDecimal {
    Empty,
    SignOrDot,
    TrailingDot(i128),
    Exact(i128),
    Rounded(i128),
    OverflowPos,
    OverflowNeg,
    Invalid,
}

fn parse_ascii_decimal(raw: &str, scale: u8, sep: char, alt: Option<char>) -> AsciiDecimal {
    let sep = sanitize_decimal_separator(sep);
    let alt = sanitize_opt_separator(alt);
    let s = raw.trim();
    if s.is_empty() {
        return AsciiDecimal::Empty;
    }
    let (neg, body) = if let Some(rest) = s.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = s.strip_prefix('+') {
        (false, rest)
    } else {
        (false, s)
    };
    if body.is_empty() {
        return AsciiDecimal::SignOrDot;
    }
    if is_single_separator(body, sep, alt) {
        return if scale == 0 { AsciiDecimal::Invalid } else { AsciiDecimal::SignOrDot };
    }
    let (int_part, frac_opt) = match body.split_once(|c| is_decimal_separator(c, sep, alt)) {
        Some((i, f)) => {
            if f.contains(|c| is_decimal_separator(c, sep, alt)) {
                return AsciiDecimal::Invalid;
            }
            (i, Some(f))
        }
        None => (body, None),
    };
    let frac = frac_opt.unwrap_or("");
    if int_part.is_empty() && frac.is_empty() {
        return AsciiDecimal::Invalid;
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return AsciiDecimal::Invalid;
    }
    let scale_usize = usize::from(scale);
    let unit = 10_u128.pow(u32::from(scale));
    let mut whole: u128 = 0;
    let mut overflow = false;
    for b in int_part.bytes() {
        let d = u128::from(b - b'0');
        match whole.checked_mul(10).and_then(|v| v.checked_add(d)) {
            Some(v) => whole = v,
            None => overflow = true,
        }
    }
    let mut frac_val: u128 = 0;
    for i in 0..scale_usize {
        let d = frac.as_bytes().get(i).map_or(0, |&b| u128::from(b - b'0'));
        frac_val = frac_val * 10 + d;
    }
    let needs_rounding = frac.len() > scale_usize;
    let round_up = needs_rounding && frac.as_bytes()[scale_usize] >= b'5';
    let mag = if overflow {
        None
    } else {
        whole
            .checked_mul(unit)
            .and_then(|v| v.checked_add(frac_val))
            .and_then(|v| if round_up { v.checked_add(1) } else { Some(v) })
    };
    let Some(mag) = mag else {
        return if neg { AsciiDecimal::OverflowNeg } else { AsciiDecimal::OverflowPos };
    };
    let max_pos = i128::MAX as u128;
    let signed = if mag == 0 {
        Some(0_i128)
    } else if !neg {
        (mag <= max_pos).then_some(mag as i128)
    } else if mag == max_pos + 1 {
        Some(i128::MIN)
    } else if mag <= max_pos {
        Some(-(mag as i128))
    } else {
        None
    };
    let Some(val) = signed else {
        return if neg { AsciiDecimal::OverflowNeg } else { AsciiDecimal::OverflowPos };
    };
    if frac_opt == Some("") {
        AsciiDecimal::TrailingDot(val)
    } else if needs_rounding {
        AsciiDecimal::Rounded(val)
    } else {
        AsciiDecimal::Exact(val)
    }
}

/// Exact fixed-point decimal codec backed by scaled `i128` integers (`value = raw / 10^scale`),
/// avoiding binary floating-point drift (for example `0.1 + 0.2 == 0.3` with `scale = 1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixedDecimalCodec {
    scale: u8,
    min: Option<i128>,
    max: Option<i128>,
    step: i128,
    page_steps: i64,
    fixed_decimals: bool,
    allow_empty: bool,
    decimal_separator: char,
    alternate_decimal_separator: Option<char>,
}

impl FixedDecimalCodec {
    /// Creates an unbounded fixed-point codec with `scale` fractional decimal places (clamped to
    /// `18`), `step_scaled = 1` (`10^-scale`), `page_steps = 10`, `fixed_decimals = false`,
    /// `allow_empty = true`, and `decimal_separator = '.'`.
    pub const fn new(scale: u8) -> Self {
        let scale = if scale > MAX_FIXED_SCALE { MAX_FIXED_SCALE } else { scale };
        Self {
            scale,
            min: None,
            max: None,
            step: 1,
            page_steps: 10,
            fixed_decimals: false,
            allow_empty: true,
            decimal_separator: '.',
            alternate_decimal_separator: None,
        }
    }

    /// Fractional decimal places (`0..=18`).
    pub const fn scale(&self) -> u8 {
        self.scale
    }

    /// Sets the inclusive minimum scaled value (`min / 10^scale`).
    pub const fn min_scaled(mut self, min: i128) -> Self {
        self.min = Some(min);
        if let Some(max) = self.max
            && min > max
        {
            self.max = Some(min);
        }
        self
    }

    /// Sets the inclusive maximum scaled value (`max / 10^scale`).
    pub const fn max_scaled(mut self, max: i128) -> Self {
        self.max = Some(max);
        if let Some(min) = self.min
            && min > max
        {
            self.max = Some(min);
        }
        self
    }

    /// Sets both inclusive minimum and maximum scaled bounds (inverted ranges collapse to
    /// `start..=start`).
    pub const fn range_scaled(mut self, range: RangeInclusive<i128>) -> Self {
        let lo = *range.start();
        let hi = *range.end();
        self.min = Some(lo);
        self.max = Some(if lo > hi { lo } else { hi });
        self
    }

    /// Sets the single-step increment in scaled units (`step / 10^scale`; non-positive falls back
    /// to `1`).
    pub const fn step_scaled(mut self, step: i128) -> Self {
        self.step = if step > 0 { step } else { 1 };
        self
    }

    /// Sets the number of discrete steps moved by `PageUp` / `PageDown` (default `10`).
    pub const fn page_steps(mut self, steps: i64) -> Self {
        self.page_steps = if steps > 0 { steps } else { 1 };
        self
    }

    /// Pads trailing fractional zeros up to [`Self::scale`] when `true` (default `false`).
    pub const fn fixed_decimals(mut self, fixed: bool) -> Self {
        self.fixed_decimals = fixed;
        self
    }

    /// Whether clearing the field yields `None` (default `true`).
    pub const fn allow_empty(mut self, allow: bool) -> Self {
        self.allow_empty = allow;
        self
    }

    /// Sets the decimal separator character used when formatting and accepted alongside `'.'`
    /// while parsing (default `'.'`).
    ///
    /// ASCII digits, signs (`'+'`, `'-'`), whitespace, and control characters fall back to `'.'`.
    pub const fn decimal_separator(mut self, sep: char) -> Self {
        self.decimal_separator = sanitize_decimal_separator(sep);
        self
    }

    /// Sets an alternate decimal separator accepted while parsing alongside
    /// `decimal_separator` and `'.'`, without changing formatted output.
    ///
    /// `'.'`, ASCII digits, signs (`'+'`, `'-'`), whitespace, and control characters normalize to
    /// `None`.
    pub const fn alternate_decimal_separator(mut self, sep: char) -> Self {
        self.alternate_decimal_separator = sanitize_alternate_decimal_separator(sep);
        self
    }

    /// Parses exact decimal text (accepting the configured separator, any alternate separator, or
    /// `'.'`) with at most [`Self::scale`] fractional digits into its scaled `i128` value.
    pub fn parse_scaled(&self, text: &str) -> Option<i128> {
        match parse_ascii_decimal(
            text,
            self.scale,
            self.decimal_separator,
            self.alternate_decimal_separator,
        ) {
            AsciiDecimal::Exact(v) => Some(v),
            _ => None,
        }
    }

    /// Parses decimal text (accepting the configured separator, any alternate separator, or
    /// `'.'`), rounding excess fractional digits half-away-from-zero to [`Self::scale`].
    pub fn parse_scaled_rounded(&self, text: &str) -> Option<i128> {
        match parse_ascii_decimal(
            text,
            self.scale,
            self.decimal_separator,
            self.alternate_decimal_separator,
        ) {
            AsciiDecimal::Exact(v) | AsciiDecimal::Rounded(v) | AsciiDecimal::TrailingDot(v) => {
                Some(v)
            }
            _ => None,
        }
    }

    /// Formats a scaled `i128` value into its canonical decimal string using the configured
    /// decimal separator.
    pub fn format_scaled(&self, raw: i128) -> String {
        self.format_scaled_with_sep(raw, self.decimal_separator)
    }

    fn format_scaled_with_sep(&self, raw: i128, sep: char) -> String {
        if self.scale == 0 {
            return raw.to_string();
        }
        let neg = raw < 0;
        let mag = raw.unsigned_abs();
        let unit = 10_u128.pow(u32::from(self.scale));
        let whole = mag / unit;
        let frac = mag % unit;
        let sign = if neg { "-" } else { "" };
        let mut s = format!("{sign}{whole}{sep}{frac:0prec$}", prec = usize::from(self.scale));
        if !self.fixed_decimals {
            let trimmed = s.trim_end_matches('0').trim_end_matches(sep);
            s.truncate(trimmed.len());
        }
        s
    }

    const fn effective_min(&self) -> i128 {
        match self.min {
            Some(lo) => lo,
            None => i128::MIN,
        }
    }

    const fn effective_max(&self) -> i128 {
        match self.max {
            Some(hi) => hi,
            None => i128::MAX,
        }
    }

    const fn in_bounds(&self, v: i128) -> bool {
        v >= self.effective_min() && v <= self.effective_max()
    }

    fn clamp(&self, v: i128) -> i128 {
        v.clamp(self.effective_min(), self.effective_max())
    }

    fn revert(&self, previous: Option<&str>) -> Option<String> {
        previous.map(|p| {
            self.parse_scaled_rounded(p)
                .map_or_else(|| p.to_owned(), |v| self.format_scaled(self.clamp(v)))
        })
    }
}

impl NumberFieldCodec for FixedDecimalCodec {
    fn parse_draft(&self, text: &str) -> CodecDraft {
        match parse_ascii_decimal(
            text,
            self.scale,
            self.decimal_separator,
            self.alternate_decimal_separator,
        ) {
            AsciiDecimal::Empty => CodecDraft::Empty,
            AsciiDecimal::SignOrDot => CodecDraft::Intermediate,
            AsciiDecimal::TrailingDot(_) => {
                if self.scale == 0 {
                    CodecDraft::Invalid
                } else {
                    CodecDraft::Intermediate
                }
            }
            AsciiDecimal::Exact(v) if self.in_bounds(v) => CodecDraft::Valid(self.format_scaled(v)),
            AsciiDecimal::Exact(_)
            | AsciiDecimal::Rounded(_)
            | AsciiDecimal::OverflowPos
            | AsciiDecimal::OverflowNeg
            | AsciiDecimal::Invalid => CodecDraft::Invalid,
        }
    }

    fn commit(&self, text: &str, previous: Option<&str>) -> Option<String> {
        match parse_ascii_decimal(
            text,
            self.scale,
            self.decimal_separator,
            self.alternate_decimal_separator,
        ) {
            AsciiDecimal::Empty if self.allow_empty => None,
            AsciiDecimal::Exact(v) | AsciiDecimal::Rounded(v) | AsciiDecimal::TrailingDot(v) => {
                Some(self.format_scaled(self.clamp(v)))
            }
            AsciiDecimal::OverflowPos => Some(self.format_scaled(self.effective_max())),
            AsciiDecimal::OverflowNeg => Some(self.format_scaled(self.effective_min())),
            AsciiDecimal::Empty | AsciiDecimal::SignOrDot | AsciiDecimal::Invalid => {
                self.revert(previous)
            }
        }
    }

    fn step(&self, current: Option<&str>, steps: i64) -> Option<String> {
        let base = current.and_then(|t| self.parse_scaled_rounded(t)).unwrap_or(0);
        let delta = i128::from(steps).saturating_mul(self.step);
        let raw = base.saturating_add(delta);
        Some(self.format_scaled(self.clamp(raw)))
    }

    fn allow_empty(&self) -> bool {
        self.allow_empty
    }

    fn page_steps(&self) -> i64 {
        self.page_steps
    }

    fn at_min(&self, current: Option<&str>) -> bool {
        current.and_then(|t| self.parse_scaled_rounded(t)).is_some_and(|v| v <= self.effective_min())
    }

    fn at_max(&self, current: Option<&str>) -> bool {
        current.and_then(|t| self.parse_scaled_rounded(t)).is_some_and(|v| v >= self.effective_max())
    }

    fn to_f64(&self, text: &str) -> Option<f64> {
        let raw = self.parse_scaled_rounded(text)?;
        self.format_scaled_with_sep(raw, '.')
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(normalize_zero)
    }

    fn range_f64(&self) -> Option<(f64, f64)> {
        let (Some(lo), Some(hi)) = (self.min, self.max) else {
            return None;
        };
        let lo_f = self.format_scaled_with_sep(lo, '.').parse::<f64>().ok()?;
        let hi_f = self.format_scaled_with_sep(hi, '.').parse::<f64>().ok()?;
        (lo_f.is_finite() && hi_f.is_finite() && lo_f <= hi_f).then_some((lo_f, hi_f))
    }

    fn step_f64(&self) -> Option<f64> {
        self.format_scaled_with_sep(self.step, '.')
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
    }

    fn from_f64(&self, value: f64) -> Option<String> {
        if !value.is_finite() {
            return None;
        }
        let s = format!("{value:.prec$}", prec = usize::from(self.scale));
        self.commit(&s, None)
    }
}
