//! Exact 64-bit integer codecs ([`Int64Codec`] and [`Uint64Codec`]) preserving full precision
//! beyond `2^53` without floating-point rounding.

use std::ops::RangeInclusive;

use super::codec::{CodecDraft, NumberFieldCodec};

enum AsciiInt {
    Empty,
    SignOnly { neg: bool },
    Value(i128),
    OverflowPos,
    OverflowNeg,
    Invalid,
}

fn parse_ascii_int(raw: &str) -> AsciiInt {
    let s = raw.trim();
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
    let mut mag: u128 = 0;
    let mut overflow = false;
    for b in body.bytes() {
        if !b.is_ascii_digit() {
            return AsciiInt::Invalid;
        }
        let d = u128::from(b - b'0');
        match mag.checked_mul(10).and_then(|v| v.checked_add(d)) {
            Some(v) => mag = v,
            None => overflow = true,
        }
    }
    if overflow {
        return if neg { AsciiInt::OverflowNeg } else { AsciiInt::OverflowPos };
    }
    if mag == 0 {
        return AsciiInt::Value(0);
    }
    let max_pos = i128::MAX as u128;
    if !neg {
        if mag <= max_pos { AsciiInt::Value(mag as i128) } else { AsciiInt::OverflowPos }
    } else if mag == max_pos + 1 {
        AsciiInt::Value(i128::MIN)
    } else if mag <= max_pos {
        AsciiInt::Value(-(mag as i128))
    } else {
        AsciiInt::OverflowNeg
    }
}

/// Exact signed 64-bit integer codec (`i64::MIN..=i64::MAX`), preserving full precision past
/// `2^53` without floating-point rounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Int64Codec {
    min: Option<i64>,
    max: Option<i64>,
    step: i64,
    page_steps: i64,
    allow_empty: bool,
}

impl Default for Int64Codec {
    fn default() -> Self {
        Self::new()
    }
}

impl Int64Codec {
    /// Creates an unbounded `i64` codec with `step = 1`, `page_steps = 10`, and `allow_empty = true`.
    pub const fn new() -> Self {
        Self { min: None, max: None, step: 1, page_steps: 10, allow_empty: true }
    }

    /// Sets the inclusive minimum bound.
    pub const fn min(mut self, min: i64) -> Self {
        self.min = Some(min);
        if let Some(max) = self.max
            && min > max
        {
            self.max = Some(min);
        }
        self
    }

    /// Sets the inclusive maximum bound.
    pub const fn max(mut self, max: i64) -> Self {
        self.max = Some(max);
        if let Some(min) = self.min
            && min > max
        {
            self.max = Some(min);
        }
        self
    }

    /// Sets both inclusive minimum and maximum bounds (inverted ranges collapse to `start..=start`).
    pub const fn range(mut self, range: RangeInclusive<i64>) -> Self {
        let lo = *range.start();
        let hi = *range.end();
        self.min = Some(lo);
        self.max = Some(if lo > hi { lo } else { hi });
        self
    }

    /// Sets the single-step increment (non-positive values fall back to `1`).
    pub const fn step(mut self, step: i64) -> Self {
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

    /// Parses canonical or user-entered ASCII integer text into an exact `i64`.
    pub fn parse(&self, text: &str) -> Option<i64> {
        match parse_ascii_int(text) {
            AsciiInt::Value(v) => i64::try_from(v).ok(),
            _ => None,
        }
    }

    /// Formats `value` into its canonical decimal string.
    pub fn format(&self, value: i64) -> String {
        value.to_string()
    }

    const fn effective_min(&self) -> i64 {
        match self.min {
            Some(lo) => lo,
            None => i64::MIN,
        }
    }

    const fn effective_max(&self) -> i64 {
        match self.max {
            Some(hi) => hi,
            None => i64::MAX,
        }
    }

    const fn in_bounds(&self, v: i64) -> bool {
        v >= self.effective_min() && v <= self.effective_max()
    }

    fn clamp_i128(&self, v: i128) -> i64 {
        let lo = i128::from(self.effective_min());
        let hi = i128::from(self.effective_max());
        v.clamp(lo, hi) as i64
    }

    fn revert(&self, previous: Option<&str>) -> Option<String> {
        previous.map(|p| {
            self.parse(p).map_or_else(|| p.to_owned(), |v| self.clamp_i128(i128::from(v)).to_string())
        })
    }
}

impl NumberFieldCodec for Int64Codec {
    fn parse_draft(&self, text: &str) -> CodecDraft {
        match parse_ascii_int(text) {
            AsciiInt::Empty => CodecDraft::Empty,
            AsciiInt::SignOnly { .. } => CodecDraft::Intermediate,
            AsciiInt::Value(v) => match i64::try_from(v) {
                Ok(n) if self.in_bounds(n) => CodecDraft::Valid(n.to_string()),
                _ => CodecDraft::Invalid,
            },
            AsciiInt::OverflowPos | AsciiInt::OverflowNeg | AsciiInt::Invalid => {
                CodecDraft::Invalid
            }
        }
    }

    fn commit(&self, text: &str, previous: Option<&str>) -> Option<String> {
        match parse_ascii_int(text) {
            AsciiInt::Empty if self.allow_empty => None,
            AsciiInt::Value(v) => Some(self.clamp_i128(v).to_string()),
            AsciiInt::OverflowPos => Some(self.effective_max().to_string()),
            AsciiInt::OverflowNeg => Some(self.effective_min().to_string()),
            AsciiInt::Empty | AsciiInt::SignOnly { .. } | AsciiInt::Invalid => {
                self.revert(previous)
            }
        }
    }

    fn step(&self, current: Option<&str>, steps: i64) -> Option<String> {
        let base = current.and_then(|t| self.parse(t)).unwrap_or(0);
        let delta = i128::from(steps).saturating_mul(i128::from(self.step));
        let raw = i128::from(base).saturating_add(delta);
        Some(self.clamp_i128(raw).to_string())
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
        let clamped = if r >= i64::MAX as f64 {
            self.effective_max()
        } else if r <= i64::MIN as f64 {
            self.effective_min()
        } else {
            self.clamp_i128(i128::from(r as i64))
        };
        Some(clamped.to_string())
    }
}

/// Exact unsigned 64-bit integer codec (`0..=u64::MAX`), preserving full precision past `2^53`
/// without floating-point rounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uint64Codec {
    min: Option<u64>,
    max: Option<u64>,
    step: u64,
    page_steps: i64,
    allow_empty: bool,
}

impl Default for Uint64Codec {
    fn default() -> Self {
        Self::new()
    }
}

impl Uint64Codec {
    /// Creates a `u64` codec (`0..=u64::MAX`) with `step = 1`, `page_steps = 10`, and
    /// `allow_empty = true`.
    pub const fn new() -> Self {
        Self { min: None, max: None, step: 1, page_steps: 10, allow_empty: true }
    }

    /// Sets the inclusive minimum bound.
    pub const fn min(mut self, min: u64) -> Self {
        self.min = Some(min);
        if let Some(max) = self.max
            && min > max
        {
            self.max = Some(min);
        }
        self
    }

    /// Sets the inclusive maximum bound.
    pub const fn max(mut self, max: u64) -> Self {
        self.max = Some(max);
        if let Some(min) = self.min
            && min > max
        {
            self.max = Some(min);
        }
        self
    }

    /// Sets both inclusive minimum and maximum bounds (inverted ranges collapse to `start..=start`).
    pub const fn range(mut self, range: RangeInclusive<u64>) -> Self {
        let lo = *range.start();
        let hi = *range.end();
        self.min = Some(lo);
        self.max = Some(if lo > hi { lo } else { hi });
        self
    }

    /// Sets the single-step increment (`0` falls back to `1`).
    pub const fn step(mut self, step: u64) -> Self {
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

    /// Parses canonical or user-entered ASCII integer text into an exact `u64`.
    pub fn parse(&self, text: &str) -> Option<u64> {
        match parse_ascii_int(text) {
            AsciiInt::Value(v) => u64::try_from(v).ok(),
            _ => None,
        }
    }

    /// Formats `value` into its canonical decimal string.
    pub fn format(&self, value: u64) -> String {
        value.to_string()
    }

    const fn effective_min(&self) -> u64 {
        match self.min {
            Some(lo) => lo,
            None => 0,
        }
    }

    const fn effective_max(&self) -> u64 {
        match self.max {
            Some(hi) => hi,
            None => u64::MAX,
        }
    }

    const fn in_bounds(&self, v: u64) -> bool {
        v >= self.effective_min() && v <= self.effective_max()
    }

    fn clamp_i128(&self, v: i128) -> u64 {
        let lo = i128::from(self.effective_min());
        let hi = i128::from(self.effective_max());
        v.clamp(lo, hi) as u64
    }

    fn revert(&self, previous: Option<&str>) -> Option<String> {
        previous.map(|p| {
            self.parse(p).map_or_else(|| p.to_owned(), |v| self.clamp_i128(i128::from(v)).to_string())
        })
    }
}

impl NumberFieldCodec for Uint64Codec {
    fn parse_draft(&self, text: &str) -> CodecDraft {
        match parse_ascii_int(text) {
            AsciiInt::Empty => CodecDraft::Empty,
            AsciiInt::SignOnly { neg: false } => CodecDraft::Intermediate,
            AsciiInt::SignOnly { neg: true } => CodecDraft::Invalid,
            AsciiInt::Value(v) => match u64::try_from(v) {
                Ok(n) if self.in_bounds(n) => CodecDraft::Valid(n.to_string()),
                _ => CodecDraft::Invalid,
            },
            AsciiInt::OverflowPos | AsciiInt::OverflowNeg | AsciiInt::Invalid => {
                CodecDraft::Invalid
            }
        }
    }

    fn commit(&self, text: &str, previous: Option<&str>) -> Option<String> {
        match parse_ascii_int(text) {
            AsciiInt::Empty if self.allow_empty => None,
            AsciiInt::Value(v) => Some(self.clamp_i128(v).to_string()),
            AsciiInt::OverflowPos => Some(self.effective_max().to_string()),
            AsciiInt::OverflowNeg => Some(self.effective_min().to_string()),
            AsciiInt::Empty | AsciiInt::SignOnly { .. } | AsciiInt::Invalid => {
                self.revert(previous)
            }
        }
    }

    fn step(&self, current: Option<&str>, steps: i64) -> Option<String> {
        let base = current.and_then(|t| self.parse(t)).unwrap_or(0);
        let delta = i128::from(steps).saturating_mul(i128::from(self.step));
        let raw = i128::from(base).saturating_add(delta);
        Some(self.clamp_i128(raw).to_string())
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
        let clamped = if r <= 0.0 {
            self.effective_min()
        } else if r >= u64::MAX as f64 {
            self.effective_max()
        } else {
            self.clamp_i128(i128::from(r as u64))
        };
        Some(clamped.to_string())
    }
}
