//! Numeric parsing, formatting, clamping, and stepping rules for [`super::NumberField`].

use super::NumberFieldState;
use super::draft::{self, DraftEvent};

/// Maximum decimal precision preserved when rounding or formatting.
const MAX_DECIMALS: u8 = 12;

/// Classification of the live text buffer while the user is typing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Draft {
    /// Empty or whitespace-only text.
    Empty,
    /// Valid in-progress prefix or trailing decimal point, such as `-`, `+`, `.`, `-.`, or `1.`.
    Intermediate,
    /// Complete finite numeric value.
    Number(f64),
    /// Non-numeric or malformed text (for example `abc`, `1.2.3`, `NaN`, `inf`).
    Invalid,
}

/// Sanitized numeric constraints shared by live editing, commit, stepping, scrubbing, and a11y
/// handlers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberFieldSpec {
    /// Optional finite inclusive minimum bound.
    pub min: Option<f64>,
    /// Optional finite inclusive maximum bound.
    pub max: Option<f64>,
    /// Positive finite single-step increment (`Up`/`Down`, stepper buttons, a11y step).
    pub step: f64,
    /// Positive finite page-step increment (`PageUp`/`PageDown`).
    pub page_step: f64,
    /// Optional maximum fractional decimal places (clamped to 12).
    pub decimals: Option<u8>,
    /// Whether trailing zeros are padded when formatting with [`Self::decimals`].
    pub fixed_decimals: bool,
    /// Whether clearing the field produces `None` instead of reverting to the last accepted value.
    pub allow_empty: bool,
}

/// Result of committing the text buffer on Enter or blur.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CommitOutcome {
    /// `Some(v)` when the accepted typed value changed.
    pub changed: Option<Option<f64>>,
    /// `Some(v)` when commit callbacks should fire.
    pub committed: Option<Option<f64>>,
}

impl NumberFieldSpec {
    /// Normalizes raw numeric field constraints: filters non-finite bounds, collapses inverted
    /// ranges to `(min, min)`, falls back non-positive/non-finite steps to `1.0`, defaults
    /// `page_step` to `step * 10.0`, and clamps `decimals` to 12.
    pub fn normalized(
        min: Option<f64>,
        max: Option<f64>,
        step: f64,
        page_step: Option<f64>,
        decimals: Option<u8>,
        fixed_decimals: bool,
        allow_empty: bool,
    ) -> NumberFieldSpec {
        let min = min.filter(|v| v.is_finite()).map(normalize_zero);
        let max = max.filter(|v| v.is_finite()).map(normalize_zero);
        let (min, max) = match (min, max) {
            (Some(lo), Some(hi)) if lo > hi => (Some(lo), Some(lo)),
            other => other,
        };
        let step = if step.is_finite() && step > 0.0 { step } else { 1.0 };
        let page_step = page_step.filter(|v| v.is_finite() && *v > 0.0).unwrap_or_else(|| {
            let scaled = step * 10.0;
            if scaled.is_finite() { scaled } else { step }
        });
        let decimals = decimals.map(|d| d.min(MAX_DECIMALS));
        NumberFieldSpec { min, max, step, page_step, decimals, fixed_decimals, allow_empty }
    }

    /// Returns `Some((min, max))` when both bounds are finite and ordered.
    pub fn finite_bounds(&self) -> Option<(f64, f64)> {
        match (self.min, self.max) {
            (Some(min), Some(max)) if min.is_finite() && max.is_finite() && min <= max => {
                Some((min, max))
            }
            _ => None,
        }
    }

    /// Clamps `v` into `[min, max]` and normalizes `-0.0` to `0.0`.
    pub fn clamp(&self, v: f64) -> f64 {
        let mut out = v;
        if let Some(min) = self.min {
            out = out.max(min);
        }
        if let Some(max) = self.max {
            out = out.min(max);
        }
        normalize_zero(out)
    }

    /// Returns whether `v` lies within the configured optional bounds.
    pub fn in_bounds(&self, v: f64) -> bool {
        self.min.is_none_or(|min| v >= min) && self.max.is_none_or(|max| v <= max)
    }

    /// Formats `v` according to `decimals` and `fixed_decimals`.
    pub fn format(&self, v: f64) -> String {
        format_number(v, self.decimals, self.fixed_decimals)
    }

    /// Parses the live text of `state`, falling back to its last accepted `value`.
    pub fn effective_number(&self, state: &NumberFieldState) -> Option<f64> {
        self.effective_number_raw(&state.edit.text, state.value)
    }

    /// Parses `text`, falling back to `value`.
    pub fn effective_number_raw(&self, text: &str, value: Option<f64>) -> Option<f64> {
        parse_commit_number(text).or(value)
    }

    /// Returns `true` when `min` is set and the field's effective value is at or below `min`.
    pub fn at_min(&self, state: &NumberFieldState) -> bool {
        self.min.is_some_and(|min| self.effective_number(state).is_some_and(|v| v <= min + 1e-12))
    }

    /// Returns `true` when `max` is set and the field's effective value is at or above `max`.
    pub fn at_max(&self, state: &NumberFieldState) -> bool {
        self.max.is_some_and(|max| self.effective_number(state).is_some_and(|v| v >= max - 1e-12))
    }

    /// Processes a live text edit without overwriting the user's in-progress text.
    ///
    /// Returns `Some(next)` when the accepted typed value changed.
    pub fn apply_input_change(&self, state: &mut NumberFieldState) -> Option<Option<f64>> {
        let (invalid, changed) = match parse_draft(&state.edit.text, self.decimals) {
            Draft::Empty if self.allow_empty => {
                state.committed_text = None;
                (false, state.value.take().map(|_| None))
            }
            Draft::Empty => (true, None),
            Draft::Intermediate => (false, None),
            Draft::Number(v) => {
                let v = normalize_zero(v);
                if self.in_bounds(v) && fits_decimals(&state.edit.text, self.decimals) {
                    let changed = state.value != Some(v);
                    state.value = Some(v);
                    state.committed_text = Some(self.format(v));
                    (false, changed.then_some(Some(v)))
                } else {
                    (true, None)
                }
            }
            Draft::Invalid => (true, None),
        };
        draft::step(&mut state.draft, DraftEvent::Edited { invalid });
        changed
    }

    /// Commits the current draft (on Enter with `force = true`, or on blur with `force = false`):
    /// clamps to bounds, rounds to `decimals`, reformats the text, or reverts invalid input to the
    /// last accepted value.
    pub fn commit(&self, state: &mut NumberFieldState, force: bool) -> CommitOutcome {
        if draft::step(&mut state.draft, DraftEvent::CommitAsked { force }).is_empty() {
            return CommitOutcome { changed: None, committed: None };
        }
        let trimmed = state.edit.text.trim();
        let next = if trimmed.is_empty() {
            if self.allow_empty {
                None
            } else {
                state.value.map(|v| self.finalize(v))
            }
        } else if let Some(parsed) = parse_commit_number(trimmed) {
            Some(self.finalize(parsed))
        } else {
            state.value.map(|v| self.finalize(v))
        };

        let formatted = next.map(|v| self.format(v)).unwrap_or_default();
        if state.edit.text != formatted {
            state.edit.replace_text(formatted.clone());
        }
        let changed = (state.value != next).then_some(next);
        state.value = next;
        state.committed_text = next.map(|_| formatted);
        draft::step(&mut state.draft, DraftEvent::Settled);
        CommitOutcome { changed, committed: Some(next) }
    }

    /// Steps the current number by `delta` (`±1` for single steps, `±10` for page steps).
    ///
    /// Returns `(changed, committed_value)`.
    pub fn step_by(
        &self,
        state: &mut NumberFieldState,
        delta: i32,
    ) -> (Option<Option<f64>>, Option<f64>) {
        let offset = match delta {
            10 => self.page_step,
            -10 => -self.page_step,
            d => f64::from(d) * self.step,
        };
        let base = self.effective_number(state).unwrap_or(0.0);
        let raw = base + offset;
        let next = if raw.is_finite() {
            let prec = self.decimals.unwrap_or_else(|| step_precision(offset.abs(), base));
            self.clamp(round_to_decimals(raw, prec))
        } else {
            self.clamp(base)
        };
        let formatted = self.format(next);
        if state.edit.text != formatted {
            state.edit.replace_text(formatted.clone());
        }
        let changed = (state.value != Some(next)).then_some(Some(next));
        state.value = Some(next);
        state.committed_text = Some(formatted);
        draft::step(&mut state.draft, DraftEvent::Settled);
        (changed, Some(next))
    }

    /// Applies an absolute numeric value from assistive technology (`ActionData::NumericValue`).
    pub fn set_numeric(
        &self,
        state: &mut NumberFieldState,
        target: f64,
    ) -> Option<(Option<Option<f64>>, Option<f64>)> {
        if !target.is_finite() {
            return None;
        }
        let next = self.finalize(target);
        let formatted = self.format(next);
        if state.edit.text != formatted {
            state.edit.replace_text(formatted.clone());
        }
        let changed = (state.value != Some(next)).then_some(Some(next));
        state.value = Some(next);
        state.committed_text = Some(formatted);
        draft::step(&mut state.draft, DraftEvent::Settled);
        Some((changed, Some(next)))
    }

    /// Applies a scrubbed numeric value to `state`, updating the formatted display text and
    /// settling any draft error.
    pub fn apply_scrub(&self, state: &mut NumberFieldState, value: f64) {
        let value = normalize_zero(value);
        let formatted = self.format(value);
        if state.edit.text != formatted {
            state.edit.replace_text(formatted.clone());
        }
        state.value = Some(value);
        state.committed_text = Some(formatted);
        draft::step(&mut state.draft, DraftEvent::Settled);
    }

    /// Restores the pre-scrub value and text after an Escape cancellation.
    pub fn restore_scrub(
        &self,
        state: &mut NumberFieldState,
        value: Option<f64>,
        text: String,
    ) {
        let value = value.filter(|v| v.is_finite()).map(normalize_zero);
        state.committed_text =
            value.map(|v| if text.is_empty() { self.format(v) } else { text.clone() });
        if state.edit.text != text {
            state.edit.replace_text(text);
        }
        state.value = value;
        draft::step(&mut state.draft, DraftEvent::Settled);
    }

    fn finalize(&self, v: f64) -> f64 {
        let rounded = self.decimals.map_or(v, |d| round_to_decimals(v, d));
        self.clamp(normalize_zero(rounded))
    }
}

/// Converts `-0.0` to `0.0`, returning all other values unchanged.
pub fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Rounds `v` to at most `decimals` fractional digits (capped at 12), normalizing `-0.0` to `0.0`.
pub fn round_to_decimals(v: f64, decimals: u8) -> f64 {
    let d = decimals.min(MAX_DECIMALS) as i32;
    let factor = 10_f64.powi(d);
    let scaled = v * factor;
    if !scaled.is_finite() {
        return normalize_zero(v);
    }
    normalize_zero(scaled.round() / factor)
}

/// Formats `v` with optional decimal precision and optional trailing-zero padding (`fixed`).
pub fn format_number(v: f64, decimals: Option<u8>, fixed: bool) -> String {
    let v = normalize_zero(v);
    match decimals {
        Some(d) => {
            let d = d.min(MAX_DECIMALS);
            let rounded = round_to_decimals(v, d);
            let mut s = format!("{rounded:.prec$}", prec = usize::from(d));
            if !fixed && d > 0 && s.contains('.') {
                let trimmed = s.trim_end_matches('0').trim_end_matches('.');
                s.truncate(trimmed.len());
            }
            s
        }
        None => format!("{v}"),
    }
}

/// Classifies an in-progress text buffer as empty, intermediate, complete finite number, or
/// invalid.
pub fn parse_draft(raw: &str, decimals: Option<u8>) -> Draft {
    let s = raw.trim();
    if s.is_empty() {
        return Draft::Empty;
    }
    if matches!(s, "-" | "+") {
        return Draft::Intermediate;
    }
    if matches!(s, "." | "-." | "+.") {
        return if decimals == Some(0) { Draft::Invalid } else { Draft::Intermediate };
    }
    let Some(parsed) = parse_commit_number(s) else {
        return Draft::Invalid;
    };
    if s.ends_with('.') {
        return if decimals == Some(0) { Draft::Invalid } else { Draft::Intermediate };
    }
    Draft::Number(parsed)
}

/// Parses an ASCII decimal number (optional leading `+`/`-`, digits, optional single `.`, at
/// least one digit). Rejects `NaN`, `inf`, and alphabetic/exponent notation.
pub fn parse_commit_number(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    let mut digits = 0usize;
    let mut dots = 0usize;
    for b in body.bytes() {
        match b {
            b'0'..=b'9' => digits += 1,
            b'.' => dots += 1,
            _ => return None,
        }
    }
    if digits == 0 || dots > 1 {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite()).map(normalize_zero)
}

fn fits_decimals(raw: &str, decimals: Option<u8>) -> bool {
    let Some(d) = decimals else { return true };
    let s = raw.trim();
    if d == 0 {
        return !s.contains('.');
    }
    match s.split_once('.') {
        None => true,
        Some((_, frac)) => frac.len() <= usize::from(d),
    }
}

pub(super) fn decimal_places(x: f64) -> u8 {
    if !x.is_finite() {
        return 0;
    }
    let s = format!("{}", x.abs());
    if let Some((mant, exp)) = s.split_once(['e', 'E']) {
        let exp: i32 = exp.parse().unwrap_or(0);
        let frac = mant.split_once('.').map_or(0, |(_, f)| f.len() as i32);
        return (frac - exp).clamp(0, i32::from(MAX_DECIMALS)) as u8;
    }
    s.split_once('.').map_or(0, |(_, f)| f.len().min(usize::from(MAX_DECIMALS)) as u8)
}

pub(super) fn step_precision(step: f64, base: f64) -> u8 {
    decimal_places(step).max(decimal_places(base)).min(MAX_DECIMALS)
}
