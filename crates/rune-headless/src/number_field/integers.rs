//! Exact 64-bit integer codecs ([`Int64Codec`] and [`Uint64Codec`]) preserving full precision
//! beyond `2^53` without floating-point rounding.

use std::ops::RangeInclusive;

use rune::DecimalSymbols;

use super::codec::{CodecDraft, NumberFieldCodec};
use super::grouping::{
    GroupedInt, format_grouped_digits, sanitize_grouping_separator, strip_grouping_int,
    trim_for_draft,
};

enum AsciiInt {
    Empty,
    SignOnly { neg: bool },
    TrailingGroup,
    Value(i128),
    OverflowPos,
    OverflowNeg,
    Invalid,
}

fn parse_ascii_int(
    raw: &str,
    group: Option<char>,
    preserve_trailing_space_group: bool,
) -> AsciiInt {
    let group = sanitize_grouping_separator(group);
    let s = if preserve_trailing_space_group {
        trim_for_draft(raw, group)
    } else {
        raw.trim()
    };
    if s.is_empty() {
        return AsciiInt::Empty;
    }
    let (neg, body) = if let Some(rest) = s.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = s.strip_prefix('+') {
        (false, rest)
    } else {
        (false, s)
    };
    if body.is_empty() {
        return AsciiInt::SignOnly { neg };
    }
    let digits = match strip_grouping_int(body, group, false) {
        GroupedInt::Digits(d) => d,
        GroupedInt::TrailingGroup => return AsciiInt::TrailingGroup,
        GroupedInt::Invalid => return AsciiInt::Invalid,
    };
    let mut mag: u128 = 0;
    let mut overflow = false;
    for b in digits.bytes() {
        let d = u128::from(b - b'0');
        match mag.checked_mul(10).and_then(|v| v.checked_add(d)) {
            Some(v) => mag = v,
            None => overflow = true,
        }
    }
    if overflow {
        return if neg {
            AsciiInt::OverflowNeg
        } else {
            AsciiInt::OverflowPos
        };
    }
    if mag == 0 {
        return AsciiInt::Value(0);
    }
    let max_pos = i128::MAX as u128;
    if !neg {
        if mag <= max_pos {
            AsciiInt::Value(mag as i128)
        } else {
            AsciiInt::OverflowPos
        }
    } else if mag == max_pos + 1 {
        AsciiInt::Value(i128::MIN)
    } else if mag <= max_pos {
        AsciiInt::Value(-(mag as i128))
    } else {
        AsciiInt::OverflowNeg
    }
}

fn sign_only_draft(neg: bool, allow_neg: bool) -> CodecDraft {
    if !neg || allow_neg {
        CodecDraft::Intermediate
    } else {
        CodecDraft::Invalid
    }
}

macro_rules! impl_integer_codec {
    (
        $(#[$meta:meta])*
        $name:ident,
        $int:ty,
        allow_neg: $allow_neg:expr,
        new_doc: $new_doc:literal,
        step_doc: $step_doc:literal,
        parse_doc: $parse_doc:literal
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct $name {
            min: Option<$int>,
            max: Option<$int>,
            step: $int,
            page_steps: i64,
            allow_empty: bool,
            grouping_separator: Option<char>,
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl $name {
            #[doc = $new_doc]
            pub const fn new() -> Self {
                Self {
                    min: None,
                    max: None,
                    step: 1,
                    page_steps: 10,
                    allow_empty: true,
                    grouping_separator: None,
                }
            }

            /// Sets the inclusive minimum bound.
            pub const fn min(mut self, min: $int) -> Self {
                self.min = Some(min);
                if let Some(max) = self.max
                    && min > max
                {
                    self.max = Some(min);
                }
                self
            }

            /// Sets the inclusive maximum bound.
            pub const fn max(mut self, max: $int) -> Self {
                self.max = Some(max);
                if let Some(min) = self.min
                    && min > max
                {
                    self.max = Some(min);
                }
                self
            }

            /// Sets both inclusive minimum and maximum bounds (inverted ranges collapse to `start..=start`).
            pub const fn range(mut self, range: RangeInclusive<$int>) -> Self {
                let lo = *range.start();
                let hi = *range.end();
                self.min = Some(lo);
                self.max = Some(if lo > hi { lo } else { hi });
                self
            }

            #[doc = $step_doc]
            pub const fn step(mut self, step: $int) -> Self {
                self.step = if step > 0 { step } else { 1 };
                self
            }

            /// Sets the number of discrete steps moved by `PageUp` / `PageDown` (default `10`).
            pub const fn page_steps(mut self, steps: i64) -> Self {
                self.page_steps = if steps > 0 { steps } else { 1 };
                self
            }

            /// Whether clearing the field yields `None` (default `true`).
            pub const fn allow_empty(mut self, allow: bool) -> Self {
                self.allow_empty = allow;
                self
            }

            /// Sets the optional thousands-grouping separator used when formatting and accepted
            /// during parsing (default `None`).
            pub const fn grouping_separator(mut self, sep: Option<char>) -> Self {
                self.grouping_separator = sanitize_grouping_separator(sep);
                self
            }

            /// Applies the thousands-grouping separator from `symbols`.
            pub const fn decimal_symbols(mut self, symbols: DecimalSymbols) -> Self {
                self.grouping_separator = sanitize_grouping_separator(symbols.grouping);
                self
            }

            /// Derives the thousands-grouping separator from a BCP 47 or POSIX locale tag via
            /// [`DecimalSymbols::from_locale`].
            pub fn locale(self, locale: &str) -> Self {
                self.decimal_symbols(DecimalSymbols::from_locale(locale))
            }

            #[doc = $parse_doc]
            pub fn parse(&self, text: &str) -> Option<$int> {
                match parse_ascii_int(text, self.grouping_separator, false) {
                    AsciiInt::Value(v) => <$int>::try_from(v).ok(),
                    _ => None,
                }
            }

            /// Formats `value` into its canonical decimal string (grouped when
            /// `grouping_separator` is configured).
            pub fn format(&self, value: $int) -> String {
                format_grouped_digits(&value.to_string(), self.grouping_separator)
            }

            const fn effective_min(&self) -> $int {
                match self.min {
                    Some(lo) => lo,
                    None => <$int>::MIN,
                }
            }

            const fn effective_max(&self) -> $int {
                match self.max {
                    Some(hi) => hi,
                    None => <$int>::MAX,
                }
            }

            const fn in_bounds(&self, v: $int) -> bool {
                v >= self.effective_min() && v <= self.effective_max()
            }

            fn clamp_i128(&self, v: i128) -> $int {
                let lo = i128::from(self.effective_min());
                let hi = i128::from(self.effective_max());
                v.clamp(lo, hi) as $int
            }

            fn revert(&self, previous: Option<&str>) -> Option<String> {
                previous.map(|p| {
                    self.parse(p).map_or_else(
                        || p.to_owned(),
                        |v| self.format(self.clamp_i128(i128::from(v))),
                    )
                })
            }
        }

        impl NumberFieldCodec for $name {
            fn parse_draft(&self, text: &str) -> CodecDraft {
                match parse_ascii_int(text, self.grouping_separator, true) {
                    AsciiInt::Empty => CodecDraft::Empty,
                    AsciiInt::SignOnly { neg } => sign_only_draft(neg, $allow_neg),
                    AsciiInt::TrailingGroup => CodecDraft::Intermediate,
                    AsciiInt::Value(v) => match <$int>::try_from(v) {
                        Ok(n) if self.in_bounds(n) => CodecDraft::Valid(self.format(n)),
                        _ => CodecDraft::Invalid,
                    },
                    AsciiInt::OverflowPos | AsciiInt::OverflowNeg | AsciiInt::Invalid => {
                        CodecDraft::Invalid
                    }
                }
            }

            fn commit(&self, text: &str, previous: Option<&str>) -> Option<String> {
                match parse_ascii_int(text, self.grouping_separator, false) {
                    AsciiInt::Empty if self.allow_empty => None,
                    AsciiInt::Value(v) => Some(self.format(self.clamp_i128(v))),
                    AsciiInt::OverflowPos => Some(self.format(self.effective_max())),
                    AsciiInt::OverflowNeg => Some(self.format(self.effective_min())),
                    AsciiInt::Empty
                    | AsciiInt::SignOnly { .. }
                    | AsciiInt::TrailingGroup
                    | AsciiInt::Invalid => self.revert(previous),
                }
            }

            fn step(&self, current: Option<&str>, steps: i64) -> Option<String> {
                let base = current.and_then(|t| self.parse(t)).unwrap_or(0);
                let delta = i128::from(steps).saturating_mul(i128::from(self.step));
                let raw = i128::from(base).saturating_add(delta);
                Some(self.format(self.clamp_i128(raw)))
            }

            fn allow_empty(&self) -> bool {
                self.allow_empty
            }

            fn page_steps(&self) -> i64 {
                self.page_steps
            }

            fn at_min(&self, current: Option<&str>) -> bool {
                current.and_then(|t| self.parse(t)).is_some_and(|v| v <= self.effective_min())
            }

            fn at_max(&self, current: Option<&str>) -> bool {
                current.and_then(|t| self.parse(t)).is_some_and(|v| v >= self.effective_max())
            }

            fn to_f64(&self, text: &str) -> Option<f64> {
                self.parse(text).map(|v| v as f64)
            }

            fn range_f64(&self) -> Option<(f64, f64)> {
                match (self.min, self.max) {
                    (Some(lo), Some(hi)) => Some((lo as f64, hi as f64)),
                    _ => None,
                }
            }

            fn step_f64(&self) -> Option<f64> {
                Some(self.step as f64)
            }

            fn from_f64(&self, value: f64) -> Option<String> {
                if !value.is_finite() {
                    return None;
                }
                let r = value.round();
                let clamped = if r <= <$int>::MIN as f64 {
                    self.effective_min()
                } else if r >= <$int>::MAX as f64 {
                    self.effective_max()
                } else {
                    self.clamp_i128(i128::from(r as $int))
                };
                Some(self.format(clamped))
            }
        }
    };
}

impl_integer_codec! {
    /// Exact signed 64-bit integer codec (`i64::MIN..=i64::MAX`), preserving full precision past
    /// `2^53` without floating-point rounding.
    Int64Codec,
    i64,
    allow_neg: true,
    new_doc: "Creates an unbounded `i64` codec with `step = 1`, `page_steps = 10`, and `allow_empty = true`.",
    step_doc: "Sets the single-step increment (non-positive values fall back to `1`).",
    parse_doc: "Parses canonical or user-entered ASCII integer text into an exact `i64`."
}

impl_integer_codec! {
    /// Exact unsigned 64-bit integer codec (`0..=u64::MAX`), preserving full precision past `2^53`
    /// without floating-point rounding.
    Uint64Codec,
    u64,
    allow_neg: false,
    new_doc: "Creates a `u64` codec (`0..=u64::MAX`) with `step = 1`, `page_steps = 10`, and `allow_empty = true`.",
    step_doc: "Sets the single-step increment (`0` falls back to `1`).",
    parse_doc: "Parses canonical or user-entered ASCII integer text into an exact `u64`."
}
