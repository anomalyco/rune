//! Exact fixed-point decimal codec ([`FixedDecimalCodec`]) backed by scaled `i128` integers.

use std::ops::RangeInclusive;

use rune::DecimalSymbols;

use super::codec::{CodecDraft, NumberFieldCodec};
use super::grouping::{
    GroupedInt, effective_grouping, format_grouped_digits, is_decimal_sep, is_single_decimal_sep,
    matches_grouping, sanitize_grouping_separator, strip_grouping_int_opt, trim_for_draft,
};
use super::spec::{
    normalize_zero, sanitize_alternate_decimal_separator, sanitize_decimal_separator,
    sanitize_opt_separator,
};

/// Maximum fractional decimal scale supported by [`FixedDecimalCodec`] (`10^18` fits in `i128`
/// alongside ~20 integer digits).
const MAX_FIXED_SCALE: u8 = 18;

/// Typed failure reason returned by [`FixedDecimalCodec`] parsing, validation, and fallible
/// constructors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FixedDecimalError {
    /// Input was empty or whitespace-only.
    Empty,
    /// Input was syntactically invalid or an incomplete non-grouped prefix (such as `"-"` or `"1."`).
    InvalidSyntax,
    /// Grouping separators were misplaced or had uneven widths (for example leading, consecutive,
    /// trailing, or non-3-digit groups under [`FixedDecimalCodec::strict_grouping`]).
    InvalidGrouping,
    /// Input contained at least one non-zero fractional digit beyond [`FixedDecimalCodec::scale`].
    ExcessPrecision,
    /// Input exceeded the representable `i128` range (positive or negative overflow).
    Overflow,
    /// Parsed value was strictly below the configured inclusive minimum bound.
    BelowMin {
        /// Inclusive minimum allowed scaled value (`min / 10^scale`).
        min: i128,
    },
    /// Parsed value was strictly above the configured inclusive maximum bound.
    AboveMax {
        /// Inclusive maximum allowed scaled value (`max / 10^scale`).
        max: i128,
    },
    /// Requested `scale` exceeded `18` (the largest scale supported by `i128`).
    ScaleOutOfRange {
        /// Maximum supported scale (`18`).
        max: u8,
    },
    /// Configured minimum bound exceeded the maximum bound.
    InvertedRange,
    /// Configured `step` or `page_steps` was zero or negative.
    NonPositiveStep,
}

impl std::fmt::Display for FixedDecimalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("value is empty"),
            Self::InvalidSyntax => f.write_str("invalid decimal syntax"),
            Self::InvalidGrouping => f.write_str("invalid thousands grouping"),
            Self::ExcessPrecision => f.write_str("too many fractional digits"),
            Self::Overflow => f.write_str("value overflows fixed decimal range"),
            Self::BelowMin { min } => write!(f, "value is below minimum scaled bound {min}"),
            Self::AboveMax { max } => write!(f, "value exceeds maximum scaled bound {max}"),
            Self::ScaleOutOfRange { max } => write!(f, "decimal scale exceeds maximum {max}"),
            Self::InvertedRange => f.write_str("minimum bound exceeds maximum bound"),
            Self::NonPositiveStep => f.write_str("step increment must be greater than zero"),
        }
    }
}

impl std::error::Error for FixedDecimalError {}

enum AsciiDecimal {
    Empty,
    SignOrDot,
    TrailingGroup,
    TrailingDot(i128),
    Exact(i128),
    Rounded(i128),
    OverflowPos,
    OverflowNeg,
    InvalidGrouping,
    Invalid,
}

fn classify_invalid_int(int_part: &str, group: Option<char>) -> AsciiDecimal {
    let grouping_only = group.is_some_and(|g| {
        int_part.chars().any(|c| matches_grouping(c, g))
            && int_part
                .chars()
                .all(|c| c.is_ascii_digit() || matches_grouping(c, g))
    });
    if grouping_only {
        AsciiDecimal::InvalidGrouping
    } else {
        AsciiDecimal::Invalid
    }
}

fn parse_ascii_decimal(
    raw: &str,
    scale: u8,
    sep: char,
    alt: Option<char>,
    group: Option<char>,
    strict_grouping: bool,
    draft_mode: bool,
) -> AsciiDecimal {
    let sep = sanitize_decimal_separator(sep);
    let alt = sanitize_opt_separator(alt);
    let group = effective_grouping(group, sep);
    let is_sep = |c: char| is_decimal_sep(c, sep, alt, group);
    let s = if strict_grouping {
        raw.trim_matches(|c: char| {
            c.is_whitespace() && !is_sep(c) && !group.is_some_and(|g| matches_grouping(c, g))
        })
    } else {
        if draft_mode {
            let draft_s = trim_for_draft(raw, group);
            let draft_body = draft_s.strip_prefix(['+', '-']).unwrap_or(draft_s);
            if !draft_body.is_empty()
                && !draft_body.contains(is_sep)
                && matches!(
                    strip_grouping_int_opt(draft_body, group, false, false, true),
                    GroupedInt::TrailingGroup
                )
            {
                return AsciiDecimal::TrailingGroup;
            }
        }
        raw.trim()
    };
    if s.is_empty() {
        return AsciiDecimal::Empty;
    }
    let (neg, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    // A lone separator with `scale == 0` falls through to the empty-digits `Invalid` below.
    if body.is_empty() || (scale != 0 && is_single_decimal_sep(body, sep, alt, group)) {
        return AsciiDecimal::SignOrDot;
    }
    let (int_part, frac_opt) = match body.split_once(is_sep) {
        Some((_, f)) if f.contains(is_sep) => return AsciiDecimal::Invalid,
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let frac = frac_opt.unwrap_or("");
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return AsciiDecimal::Invalid;
    }
    let allow_incomplete_last = draft_mode && frac_opt.is_none();
    let int_digits = match strip_grouping_int_opt(
        int_part,
        group,
        !frac.is_empty(),
        strict_grouping,
        allow_incomplete_last,
    ) {
        GroupedInt::Digits(d) => d,
        GroupedInt::TrailingGroup if frac_opt.is_none() => return AsciiDecimal::TrailingGroup,
        GroupedInt::TrailingGroup => return AsciiDecimal::InvalidGrouping,
        GroupedInt::Invalid => return classify_invalid_int(int_part, group),
    };
    if int_digits.is_empty() && frac.is_empty() {
        return AsciiDecimal::Invalid;
    }
    let scale_usize = usize::from(scale);
    let excess = frac.as_bytes().get(scale_usize..).unwrap_or(&[]);
    let needs_rounding = excess.iter().any(|&b| b != b'0');
    let round_up = needs_rounding && excess[0] >= b'5';
    // Every prefix of the scaled digits is at most the full value, so a checked digit fold
    // overflows exactly when `whole * 10^scale + frac` does.
    let padded = (0..scale_usize).map(|i| frac.as_bytes().get(i).copied().unwrap_or(b'0'));
    let push_digit = |m: u128, b: u8| m.checked_mul(10)?.checked_add(u128::from(b - b'0'));
    let mag = int_digits
        .bytes()
        .chain(padded)
        .try_fold(0_u128, push_digit)
        .and_then(|m| m.checked_add(u128::from(round_up)));
    let signed = match neg {
        true => mag.and_then(|m| 0_i128.checked_sub_unsigned(m)),
        false => mag.and_then(|m| i128::try_from(m).ok()),
    };
    let val = match signed {
        Some(val) => val,
        None if neg => return AsciiDecimal::OverflowNeg,
        None => return AsciiDecimal::OverflowPos,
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
    grouping_separator: Option<char>,
    format_grouping: bool,
    strict_grouping: bool,
}

impl FixedDecimalCodec {
    /// Creates an unbounded fixed-point codec with `scale` fractional decimal places (clamped to
    /// `18`), `step_scaled = 1` (`10^-scale`), `page_steps = 10`, `fixed_decimals = false`,
    /// `allow_empty = true`, and `decimal_separator = '.'`.
    pub const fn new(scale: u8) -> Self {
        let scale = if scale > MAX_FIXED_SCALE {
            MAX_FIXED_SCALE
        } else {
            scale
        };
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
            grouping_separator: None,
            format_grouping: true,
            strict_grouping: false,
        }
    }

    /// Fallible counterpart to [`Self::new`], returning [`FixedDecimalError::ScaleOutOfRange`]
    /// when `scale > 18` instead of silently clamping.
    pub const fn try_new(scale: u8) -> Result<Self, FixedDecimalError> {
        if scale > MAX_FIXED_SCALE {
            return Err(FixedDecimalError::ScaleOutOfRange {
                max: MAX_FIXED_SCALE,
            });
        }
        Ok(Self::new(scale))
    }

    /// Fallible counterpart to [`Self::range_scaled`], rejecting inverted ranges (`start > end`).
    pub const fn try_range_scaled(
        mut self,
        range: RangeInclusive<i128>,
    ) -> Result<Self, FixedDecimalError> {
        let lo = *range.start();
        let hi = *range.end();
        if lo > hi {
            return Err(FixedDecimalError::InvertedRange);
        }
        self.min = Some(lo);
        self.max = Some(hi);
        Ok(self)
    }

    /// Fallible counterpart to [`Self::step_scaled`], rejecting `step <= 0`.
    pub const fn try_step_scaled(mut self, step: i128) -> Result<Self, FixedDecimalError> {
        if step <= 0 {
            return Err(FixedDecimalError::NonPositiveStep);
        }
        self.step = step;
        Ok(self)
    }

    /// Fallible counterpart to [`Self::page_steps`], rejecting `steps <= 0`.
    pub const fn try_page_steps(mut self, steps: i64) -> Result<Self, FixedDecimalError> {
        if steps <= 0 {
            return Err(FixedDecimalError::NonPositiveStep);
        }
        self.page_steps = steps;
        Ok(self)
    }

    /// Fractional decimal places (`0..=18`).
    pub const fn scale(&self) -> u8 {
        self.scale
    }

    /// Configured inclusive minimum scaled value (`min / 10^scale`), or `None` when unbounded.
    pub const fn min(&self) -> Option<i128> {
        self.min
    }

    /// Configured inclusive maximum scaled value (`max / 10^scale`), or `None` when unbounded.
    pub const fn max(&self) -> Option<i128> {
        self.max
    }

    /// Configured single-step increment in scaled units (`step / 10^scale`).
    pub const fn step_value(&self) -> i128 {
        self.step
    }

    /// Configured number of discrete steps moved by `PageUp` / `PageDown`.
    pub const fn page_step_count(&self) -> i64 {
        self.page_steps
    }

    /// Whether [`Self::format_scaled`] pads trailing fractional zeros up to [`Self::scale`].
    pub const fn is_fixed_decimals(&self) -> bool {
        self.fixed_decimals
    }

    /// Whether clearing the field yields `None`.
    pub const fn allows_empty(&self) -> bool {
        self.allow_empty
    }

    /// Configured primary decimal separator character.
    pub const fn decimal_sep(&self) -> char {
        self.decimal_separator
    }

    /// Configured optional alternate decimal separator accepted while parsing.
    pub const fn alternate_decimal_sep(&self) -> Option<char> {
        self.alternate_decimal_separator
    }

    /// Configured optional thousands-grouping separator.
    pub const fn grouping_sep(&self) -> Option<char> {
        self.grouping_separator
    }

    /// Whether [`Self::format_scaled`] emits the configured grouping separator (default `true`).
    pub const fn formats_grouping(&self) -> bool {
        self.format_grouping
    }

    /// Whether strict 3-digit thousands-grouping widths are enforced on parse (default `false`).
    pub const fn is_strict_grouping(&self) -> bool {
        self.strict_grouping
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

    /// Sets the optional thousands-grouping separator used when formatting and accepted during
    /// parsing (default `None`).
    pub const fn grouping_separator(mut self, sep: Option<char>) -> Self {
        self.grouping_separator = sanitize_grouping_separator(sep);
        self
    }

    /// Controls whether [`Self::format_scaled`] inserts the configured grouping separator
    /// (default `true`). Set to `false` to accept optional grouping on parse while formatting
    /// ungrouped output.
    pub const fn format_grouping(mut self, format: bool) -> Self {
        self.format_grouping = format;
        self
    }

    /// Enables opt-in strict 3-digit thousands-grouping validation when a grouping separator is
    /// configured (default `false` to preserve permissive legacy/locale parsing). While enabled,
    /// in-progress live drafts such as `"1,2"` or `"1,23"` (before a decimal separator) remain
    /// [`CodecDraft::Intermediate`], while finalized parses/commits and malformed groups
    /// (`"12,34.00"`, `"1,2345"`, `"1234,5"`, `",123"`, `"1,,234"`) are rejected.
    pub const fn strict_grouping(mut self, strict: bool) -> Self {
        self.strict_grouping = strict;
        self
    }

    /// Applies both decimal and grouping separators from `symbols`.
    pub const fn decimal_symbols(mut self, symbols: DecimalSymbols) -> Self {
        self.decimal_separator = sanitize_decimal_separator(symbols.decimal);
        self.grouping_separator = sanitize_grouping_separator(symbols.grouping);
        self
    }

    /// Derives decimal and grouping separators from a BCP 47 or POSIX locale tag via
    /// [`DecimalSymbols::from_locale`].
    pub fn locale(self, locale: &str) -> Self {
        self.decimal_symbols(DecimalSymbols::from_locale(locale))
    }

    fn parse(&self, text: &str) -> AsciiDecimal {
        parse_ascii_decimal(
            text,
            self.scale,
            self.decimal_separator,
            self.alternate_decimal_separator,
            self.grouping_separator,
            self.strict_grouping,
            false,
        )
    }

    fn parse_draft_raw(&self, text: &str) -> AsciiDecimal {
        parse_ascii_decimal(
            text,
            self.scale,
            self.decimal_separator,
            self.alternate_decimal_separator,
            self.grouping_separator,
            self.strict_grouping,
            true,
        )
    }

    /// Parses exact decimal text (accepting the configured separator, any alternate separator, or
    /// `'.'`, plus exact all-zero trailing fractional digits beyond [`Self::scale`]) into its
    /// scaled `i128` value without applying [`Self::min`] / [`Self::max`] bounds.
    pub fn parse_scaled(&self, text: &str) -> Option<i128> {
        self.try_parse_scaled(text).ok()
    }

    /// Like [`Self::parse_scaled`], returning a typed [`FixedDecimalError`] instead of `None`
    /// (without applying [`Self::min`] / [`Self::max`] bounds).
    pub fn try_parse_scaled(&self, text: &str) -> Result<i128, FixedDecimalError> {
        match self.parse(text) {
            AsciiDecimal::Exact(v) => Ok(v),
            AsciiDecimal::Empty => Err(FixedDecimalError::Empty),
            AsciiDecimal::Rounded(_) => Err(FixedDecimalError::ExcessPrecision),
            AsciiDecimal::OverflowPos | AsciiDecimal::OverflowNeg => {
                Err(FixedDecimalError::Overflow)
            }
            AsciiDecimal::TrailingGroup | AsciiDecimal::InvalidGrouping => {
                Err(FixedDecimalError::InvalidGrouping)
            }
            AsciiDecimal::SignOrDot | AsciiDecimal::TrailingDot(_) | AsciiDecimal::Invalid => {
                Err(FixedDecimalError::InvalidSyntax)
            }
        }
    }

    /// Like [`Self::try_parse_scaled`], and also checks configured [`Self::min`] / [`Self::max`]
    /// bounds (returning [`FixedDecimalError::BelowMin`] or [`FixedDecimalError::AboveMax`]).
    pub fn parse_detailed(&self, text: &str) -> Result<i128, FixedDecimalError> {
        let value = self.try_parse_scaled(text)?;
        if let Some(min) = self.min
            && value < min
        {
            return Err(FixedDecimalError::BelowMin { min });
        }
        if let Some(max) = self.max
            && value > max
        {
            return Err(FixedDecimalError::AboveMax { max });
        }
        Ok(value)
    }

    /// Parses decimal text (accepting the configured separator, any alternate separator, or
    /// `'.'`), rounding excess fractional digits half-away-from-zero to [`Self::scale`].
    pub fn parse_scaled_rounded(&self, text: &str) -> Option<i128> {
        match self.parse(text) {
            AsciiDecimal::Exact(v) | AsciiDecimal::Rounded(v) | AsciiDecimal::TrailingDot(v) => {
                Some(v)
            }
            _ => None,
        }
    }

    /// Formats a scaled `i128` value into its canonical decimal string using the configured
    /// decimal and grouping separators.
    pub fn format_scaled(&self, raw: i128) -> String {
        let group = if self.format_grouping {
            effective_grouping(self.grouping_separator, self.decimal_separator)
        } else {
            None
        };
        self.format_scaled_with_sep(raw, self.decimal_separator, group)
    }

    fn format_scaled_with_sep(&self, raw: i128, sep: char, group: Option<char>) -> String {
        if self.scale == 0 {
            return format_grouped_digits(&raw.to_string(), group);
        }
        let (mag, unit) = (raw.unsigned_abs(), 10_u128.pow(u32::from(self.scale)));
        let (whole, frac, sign) = (mag / unit, mag % unit, if raw < 0 { "-" } else { "" });
        let grouped_whole = format_grouped_digits(&format!("{sign}{whole}"), group);
        let prec = usize::from(self.scale);
        let mut s = format!("{grouped_whole}{sep}{frac:0prec$}");
        if !self.fixed_decimals {
            let trimmed = s.trim_end_matches('0').trim_end_matches(sep);
            s.truncate(trimmed.len());
        }
        s
    }

    fn effective_min(&self) -> i128 {
        self.min.unwrap_or(i128::MIN)
    }

    fn effective_max(&self) -> i128 {
        self.max.unwrap_or(i128::MAX)
    }

    fn in_bounds(&self, v: i128) -> bool {
        (self.effective_min()..=self.effective_max()).contains(&v)
    }

    fn parse_current(&self, current: Option<&str>) -> Option<i128> {
        current.and_then(|t| self.parse_scaled_rounded(t))
    }

    /// Finite `f64` of a scaled value via its ungrouped `'.'`-separated decimal text.
    fn dot_f64(&self, raw: i128) -> Option<f64> {
        let s = self.format_scaled_with_sep(raw, '.', None);
        s.parse::<f64>().ok().filter(|v| v.is_finite())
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
        match self.parse_draft_raw(text) {
            AsciiDecimal::Empty => CodecDraft::Empty,
            AsciiDecimal::TrailingDot(_) if self.scale == 0 => CodecDraft::Invalid,
            AsciiDecimal::SignOrDot
            | AsciiDecimal::TrailingGroup
            | AsciiDecimal::TrailingDot(_) => CodecDraft::Intermediate,
            AsciiDecimal::Exact(v) if self.in_bounds(v) => CodecDraft::Valid(self.format_scaled(v)),
            _ => CodecDraft::Invalid,
        }
    }

    fn commit(&self, text: &str, previous: Option<&str>) -> Option<String> {
        match self.parse(text) {
            AsciiDecimal::Empty if self.allow_empty => None,
            AsciiDecimal::Exact(v) | AsciiDecimal::Rounded(v) | AsciiDecimal::TrailingDot(v) => {
                Some(self.format_scaled(self.clamp(v)))
            }
            AsciiDecimal::OverflowPos => Some(self.format_scaled(self.effective_max())),
            AsciiDecimal::OverflowNeg => Some(self.format_scaled(self.effective_min())),
            AsciiDecimal::Empty
            | AsciiDecimal::SignOrDot
            | AsciiDecimal::TrailingGroup
            | AsciiDecimal::InvalidGrouping
            | AsciiDecimal::Invalid => self.revert(previous),
        }
    }

    fn step(&self, current: Option<&str>, steps: i64) -> Option<String> {
        let delta = i128::from(steps).saturating_mul(self.step);
        let base = self.parse_current(current).unwrap_or(0);
        Some(self.format_scaled(self.clamp(base.saturating_add(delta))))
    }

    fn allow_empty(&self) -> bool {
        self.allow_empty
    }

    fn page_steps(&self) -> i64 {
        self.page_steps
    }

    fn at_min(&self, current: Option<&str>) -> bool {
        matches!(self.parse_current(current), Some(v) if v <= self.effective_min())
    }

    fn at_max(&self, current: Option<&str>) -> bool {
        matches!(self.parse_current(current), Some(v) if v >= self.effective_max())
    }

    fn to_f64(&self, text: &str) -> Option<f64> {
        let raw = self.parse_scaled_rounded(text)?;
        self.dot_f64(raw).map(normalize_zero)
    }

    fn range_f64(&self) -> Option<(f64, f64)> {
        let (Some(lo), Some(hi)) = (self.min, self.max) else {
            return None;
        };
        let (lo_f, hi_f) = (self.dot_f64(lo)?, self.dot_f64(hi)?);
        (lo_f <= hi_f).then_some((lo_f, hi_f))
    }

    fn step_f64(&self) -> Option<f64> {
        self.dot_f64(self.step).filter(|v| *v > 0.0)
    }

    fn from_f64(&self, value: f64) -> Option<String> {
        if !value.is_finite() {
            return None;
        }
        let prec = usize::from(self.scale);
        let raw_ascii = format!("{value:.prec$}");
        match parse_ascii_decimal(&raw_ascii, self.scale, '.', None, None, false, false) {
            AsciiDecimal::Exact(v) | AsciiDecimal::Rounded(v) | AsciiDecimal::TrailingDot(v) => {
                Some(self.format_scaled(self.clamp(v)))
            }
            AsciiDecimal::OverflowPos => Some(self.format_scaled(self.effective_max())),
            AsciiDecimal::OverflowNeg => Some(self.format_scaled(self.effective_min())),
            _ => None,
        }
    }
}
