//! Numeric parsing, formatting, clamping, and stepping rules for [`super::NumberField`].

use super::NumberFieldState;
use super::draft::{self, DraftEvent, DraftState};
use super::grouping::{
    GroupedInt, effective_grouping, format_grouped_number, is_decimal_sep, is_single_decimal_sep,
    strip_grouping_int, trim_for_draft,
};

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
    /// Decimal separator character used when formatting and accepted alongside `'.'` while
    /// parsing (default `'.'`).
    pub decimal_separator: char,
    /// Optional alternate decimal separator accepted during draft and commit parsing alongside
    /// [`Self::decimal_separator`] and `'.'` without changing formatted output (default `None`).
    pub alternate_decimal_separator: Option<char>,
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
        NumberFieldSpec {
            min,
            max,
            step,
            page_step,
            decimals,
            fixed_decimals,
            allow_empty,
            decimal_separator: '.',
            alternate_decimal_separator: None,
        }
    }

    /// Sets the decimal separator character used when formatting and accepted alongside `'.'`
    /// while parsing (default `'.'`).
    ///
    /// ASCII digits, signs (`'+'`, `'-'`), whitespace, and control characters fall back to `'.'`.
    pub const fn decimal_separator(mut self, sep: char) -> Self {
        self.decimal_separator = sanitize_decimal_separator(sep);
        self
    }

    /// Sets an alternate decimal separator character accepted during draft and commit parsing
    /// alongside [`Self::decimal_separator`] and `'.'`, without changing formatted output.
    ///
    /// `'.'`, ASCII digits, signs (`'+'`, `'-'`), whitespace, and control characters normalize to
    /// `None`.
    pub const fn alternate_decimal_separator(mut self, sep: char) -> Self {
        self.alternate_decimal_separator = sanitize_alternate_decimal_separator(sep);
        self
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

    /// Formats `v` according to `decimals`, `fixed_decimals`, and `decimal_separator`.
    pub fn format(&self, v: f64) -> String {
        self.format_with_grouping(v, None)
    }

    /// Formats `v` according to `decimals`, `fixed_decimals`, `decimal_separator`, and an
    /// optional thousands-grouping separator `group`.
    pub fn format_with_grouping(&self, v: f64, group: Option<char>) -> String {
        let sep = sanitize_decimal_separator(self.decimal_separator);
        let plain = format_number(v, self.decimals, self.fixed_decimals);
        format_grouped_number(&plain, sep, group)
    }

    /// Syncs an untouched pristine `state` (such as `NumberFieldState::new(Some(1.5))` whose
    /// initial text is generic ASCII `"1.5"`) to this spec's locale-formatted display without
    /// altering `state.value`.
    pub(super) fn sync_pristine_with_grouping(
        &self,
        state: &mut NumberFieldState,
        group: Option<char>,
    ) {
        if state.is_pristine()
            && let Some(v) = state.value
        {
            let formatted = self.format_with_grouping(v, group);
            if state.edit.text != formatted {
                state.set_value_formatted(Some(v), formatted);
            }
        }
    }

    pub(super) const fn needs_pristine_sync(&self, group: Option<char>) -> bool {
        self.decimal_separator != '.' || group.is_some() || self.decimals.is_some()
    }

    /// Parses the live text of `state`, falling back to its last accepted `value`.
    pub fn effective_number(&self, state: &NumberFieldState) -> Option<f64> {
        self.effective_number_with_grouping(state, None)
    }

    /// Grouping-aware counterpart to [`Self::effective_number`].
    pub fn effective_number_with_grouping(
        &self,
        state: &NumberFieldState,
        group: Option<char>,
    ) -> Option<f64> {
        if state.is_pristine() {
            return state.value;
        }
        self.effective_number_raw_with_grouping(&state.edit.text, state.value, group)
    }

    /// Parses `text`, falling back to `value`.
    pub fn effective_number_raw(&self, text: &str, value: Option<f64>) -> Option<f64> {
        self.effective_number_raw_with_grouping(text, value, None)
    }

    /// Grouping-aware counterpart to [`Self::effective_number_raw`].
    pub fn effective_number_raw_with_grouping(
        &self,
        text: &str,
        value: Option<f64>,
        group: Option<char>,
    ) -> Option<f64> {
        parse_commit_number_with_sep(
            text,
            self.decimal_separator,
            self.alternate_decimal_separator,
            group,
        )
        .or(value)
    }

    /// Returns `true` when `min` is set and the field's effective value is at or below `min`.
    pub fn at_min(&self, state: &NumberFieldState) -> bool {
        self.at_min_with_grouping(state, None)
    }

    /// Grouping-aware counterpart to [`Self::at_min`].
    pub fn at_min_with_grouping(&self, state: &NumberFieldState, group: Option<char>) -> bool {
        self.min.is_some_and(|min| {
            self.effective_number_with_grouping(state, group)
                .is_some_and(|v| v <= min + 1e-12)
        })
    }

    /// Returns `true` when `max` is set and the field's effective value is at or above `max`.
    pub fn at_max(&self, state: &NumberFieldState) -> bool {
        self.at_max_with_grouping(state, None)
    }

    /// Grouping-aware counterpart to [`Self::at_max`].
    pub fn at_max_with_grouping(&self, state: &NumberFieldState, group: Option<char>) -> bool {
        self.max.is_some_and(|max| {
            self.effective_number_with_grouping(state, group)
                .is_some_and(|v| v >= max - 1e-12)
        })
    }

    /// Processes a live text edit without overwriting the user's in-progress text.
    ///
    /// When the trimmed text matches [`Self::format`] of an in-bounds
    /// [`NumberFieldState::value`], the stored exact value is preserved and `None` is returned.
    ///
    /// Returns `Some(next)` when the accepted typed value changed.
    pub fn apply_input_change(&self, state: &mut NumberFieldState) -> Option<Option<f64>> {
        self.apply_input_change_with_grouping(state, None)
    }

    /// Grouping-aware counterpart to [`Self::apply_input_change`].
    pub fn apply_input_change_with_grouping(
        &self,
        state: &mut NumberFieldState,
        group: Option<char>,
    ) -> Option<Option<f64>> {
        let sep = self.decimal_separator;
        let alt = self.alternate_decimal_separator;
        let (invalid, changed) =
            match parse_draft_with_sep(&state.edit.text, self.decimals, sep, alt, group) {
            Draft::Empty if self.allow_empty => {
                state.committed_text = None;
                (false, state.value.take().map(|_| None))
            }
            Draft::Empty => (true, None),
            Draft::Intermediate => (false, None),
            Draft::Number(v) => {
                let trimmed = state.edit.text.trim();
                if let Some((exact, formatted)) =
                    self.preserved_formatted(state.value, trimmed, group)
                {
                    state.value = Some(exact);
                    state.committed_text = Some(formatted);
                    (false, None)
                } else {
                    let v = normalize_zero(v);
                    if self.in_bounds(v)
                        && fits_decimals_with_sep(&state.edit.text, self.decimals, sep, alt, group)
                    {
                        let changed = state.value != Some(v);
                        state.value = Some(v);
                        state.committed_text = Some(self.format_with_grouping(v, group));
                        (false, changed.then_some(Some(v)))
                    } else {
                        (true, None)
                    }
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
        self.commit_with_grouping(state, force, None)
    }

    /// Grouping-aware counterpart to [`Self::commit`].
    pub fn commit_with_grouping(
        &self,
        state: &mut NumberFieldState,
        force: bool,
        group: Option<char>,
    ) -> CommitOutcome {
        self.commit_with_options(state, force, group, false)
    }

    /// Commits the current draft with optional grouping and invalid-draft preservation.
    ///
    /// When `preserve_invalid` is `true`, invalid, disallowed-empty, out-of-bounds,
    /// excess-decimals, or non-committable intermediate (`"-"`, `"."`) drafts keep
    /// `state.edit.text` untouched, mark `state.draft = DraftState::Invalid`, leave the last
    /// accepted value intact, and suppress commit callbacks.
    pub(super) fn commit_with_options(
        &self,
        state: &mut NumberFieldState,
        force: bool,
        group: Option<char>,
        preserve_invalid: bool,
    ) -> CommitOutcome {
        let pristine_value = state.is_pristine().then_some(state.value).flatten();
        if draft::step(&mut state.draft, DraftEvent::CommitAsked { force }).is_empty() {
            return CommitOutcome { changed: None, committed: None };
        }
        let trimmed = state.edit.text.trim();
        let (next, formatted) = if trimmed.is_empty() {
            if self.allow_empty {
                (None, String::new())
            } else if preserve_invalid {
                draft::step(&mut state.draft, DraftEvent::Edited { invalid: true });
                return CommitOutcome { changed: None, committed: None };
            } else {
                let reverted = self.revert_value(state.value);
                let fmt = reverted.map(|v| self.format_with_grouping(v, group)).unwrap_or_default();
                (reverted, fmt)
            }
        } else if let Some((exact, fmt)) = self.preserved_formatted(state.value, trimmed, group) {
            (Some(exact), fmt)
        } else if let Some(exact) = pristine_value {
            if self.in_bounds(exact) {
                (Some(exact), self.format_with_grouping(exact, group))
            } else if preserve_invalid {
                draft::step(&mut state.draft, DraftEvent::Edited { invalid: true });
                return CommitOutcome { changed: None, committed: None };
            } else {
                let v = self.finalize(exact);
                (Some(v), self.format_with_grouping(v, group))
            }
        } else if let Some(parsed) = parse_commit_number_with_sep(
            trimmed,
            self.decimal_separator,
            self.alternate_decimal_separator,
            group,
        ) {
            if preserve_invalid
                && (!self.in_bounds(parsed)
                    || !fits_decimals_with_sep(
                        trimmed,
                        self.decimals,
                        self.decimal_separator,
                        self.alternate_decimal_separator,
                        group,
                    ))
            {
                draft::step(&mut state.draft, DraftEvent::Edited { invalid: true });
                return CommitOutcome { changed: None, committed: None };
            }
            let v = self.finalize(parsed);
            (Some(v), self.format_with_grouping(v, group))
        } else if preserve_invalid {
            draft::step(&mut state.draft, DraftEvent::Edited { invalid: true });
            return CommitOutcome { changed: None, committed: None };
        } else {
            let reverted = self.revert_value(state.value);
            let fmt = reverted.map(|v| self.format_with_grouping(v, group)).unwrap_or_default();
            (reverted, fmt)
        };

        if state.edit.text != formatted {
            state.edit.replace_text(formatted.clone());
        }
        let changed = (state.value != next).then_some(next);
        state.value = next;
        state.committed_text = next.map(|_| formatted);
        draft::step(&mut state.draft, DraftEvent::Settled);
        CommitOutcome { changed, committed: Some(next) }
    }

    /// Reverts an uncommitted or invalid live draft back to `committed_text` (or the formatted
    /// accepted `value`) and settles [`DraftState`] without firing commit callbacks (used on
    /// plain `Escape` while editing).
    pub(super) fn cancel_draft_with_grouping(
        &self,
        state: &mut NumberFieldState,
        group: Option<char>,
    ) -> bool {
        if state.draft == DraftState::Synced {
            return false;
        }
        let fallback;
        let display = match (&state.committed_text, state.value) {
            (Some(c), _) => c.as_str(),
            (None, Some(v)) => {
                fallback = self.format_with_grouping(v, group);
                fallback.as_str()
            }
            (None, None) => "",
        };
        if state.edit.text != display {
            state.edit.replace_text(display.to_owned());
        }
        if state.committed_text.is_none() && state.value.is_some() {
            state.committed_text = Some(display.to_owned());
        }
        draft::step(&mut state.draft, DraftEvent::Settled);
        true
    }

    /// Steps the current number by `delta` (`±1` for single steps, `±10` for page steps).
    ///
    /// Returns `(changed, committed_value)`.
    pub fn step_by(
        &self,
        state: &mut NumberFieldState,
        delta: i32,
    ) -> (Option<Option<f64>>, Option<f64>) {
        self.step_by_with_grouping(state, delta, None)
    }

    /// Grouping-aware counterpart to [`Self::step_by`].
    pub fn step_by_with_grouping(
        &self,
        state: &mut NumberFieldState,
        delta: i32,
        group: Option<char>,
    ) -> (Option<Option<f64>>, Option<f64>) {
        let offset = match delta {
            10 => self.page_step,
            -10 => -self.page_step,
            d => f64::from(d) * self.step,
        };
        let base = self.effective_number_with_grouping(state, group).unwrap_or(0.0);
        let raw = base + offset;
        let next = if raw.is_finite() {
            let prec = self.decimals.unwrap_or_else(|| step_precision(offset.abs(), base));
            self.clamp(round_to_decimals(raw, prec))
        } else {
            self.clamp(base)
        };
        let formatted = self.format_with_grouping(next, group);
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
        self.set_numeric_with_grouping(state, target, None)
    }

    /// Grouping-aware counterpart to [`Self::set_numeric`].
    pub fn set_numeric_with_grouping(
        &self,
        state: &mut NumberFieldState,
        target: f64,
        group: Option<char>,
    ) -> Option<(Option<Option<f64>>, Option<f64>)> {
        if !target.is_finite() {
            return None;
        }
        let next = self.finalize(target);
        let formatted = self.format_with_grouping(next, group);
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
        self.apply_scrub_with_grouping(state, value, None);
    }

    /// Grouping-aware counterpart to [`Self::apply_scrub`].
    pub fn apply_scrub_with_grouping(
        &self,
        state: &mut NumberFieldState,
        value: f64,
        group: Option<char>,
    ) {
        let value = normalize_zero(value);
        let formatted = self.format_with_grouping(value, group);
        if state.edit.text != formatted {
            state.edit.replace_text(formatted.clone());
        }
        state.value = Some(value);
        state.committed_text = Some(formatted);
        draft::step(&mut state.draft, DraftEvent::Settled);
    }

    /// Restores the pre-scrub value and text after an Escape cancellation.
    pub fn restore_scrub(&self, state: &mut NumberFieldState, value: Option<f64>, text: String) {
        self.restore_scrub_with_grouping(state, value, text, None);
    }

    /// Grouping-aware counterpart to [`Self::restore_scrub`].
    pub fn restore_scrub_with_grouping(
        &self,
        state: &mut NumberFieldState,
        value: Option<f64>,
        text: String,
        group: Option<char>,
    ) {
        let value = value.filter(|v| v.is_finite()).map(normalize_zero);
        state.committed_text = value.map(|v| {
            if text.is_empty() {
                self.format_with_grouping(v, group)
            } else {
                text.clone()
            }
        });
        if state.edit.text != text {
            state.edit.replace_text(text);
        }
        state.value = value;
        draft::step(&mut state.draft, DraftEvent::Settled);
    }

    fn preserved_formatted(
        &self,
        value: Option<f64>,
        trimmed: &str,
        group: Option<char>,
    ) -> Option<(f64, String)> {
        let exact = value.filter(|v| v.is_finite()).map(normalize_zero)?;
        if !self.in_bounds(exact) {
            return None;
        }
        let formatted = self.format_with_grouping(exact, group);
        (trimmed == formatted).then_some((exact, formatted))
    }

    fn revert_value(&self, value: Option<f64>) -> Option<f64> {
        value.filter(|v| v.is_finite()).map(|v| {
            let v = normalize_zero(v);
            if self.in_bounds(v) { v } else { self.finalize(v) }
        })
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

/// Normalizes a decimal separator, falling back to `'.'` for ASCII digits, signs, whitespace,
/// or control characters.
pub(super) const fn sanitize_decimal_separator(sep: char) -> char {
    if sep.is_ascii_digit()
        || sep.is_ascii_whitespace()
        || sep.is_ascii_control()
        || matches!(
            sep,
            '+' | '-'
                | '\u{0080}'..='\u{009F}'
                | '\u{00A0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
        )
    {
        '.'
    } else {
        sep
    }
}

pub(super) const fn sanitize_alternate_decimal_separator(sep: char) -> Option<char> {
    let sanitized = sanitize_decimal_separator(sep);
    if sanitized == '.' { None } else { Some(sanitized) }
}

pub(super) const fn sanitize_opt_separator(alt: Option<char>) -> Option<char> {
    match alt {
        Some(c) => sanitize_alternate_decimal_separator(c),
        None => None,
    }
}

/// Classifies an in-progress text buffer as empty, intermediate, complete finite number, or
/// invalid.
pub fn parse_draft(raw: &str, decimals: Option<u8>) -> Draft {
    parse_draft_with_sep(raw, decimals, '.', None, None)
}

fn parse_draft_with_sep(
    raw: &str,
    decimals: Option<u8>,
    sep: char,
    alt: Option<char>,
    group: Option<char>,
) -> Draft {
    let sep = sanitize_decimal_separator(sep);
    let alt = sanitize_opt_separator(alt);
    let group = effective_grouping(group, sep);
    let draft_s = trim_for_draft(raw, group);
    if draft_s.is_empty() {
        return Draft::Empty;
    }
    let draft_body = draft_s.strip_prefix(['+', '-']).unwrap_or(draft_s);
    if draft_body.is_empty() {
        return Draft::Intermediate;
    }
    if is_single_decimal_sep(draft_body, sep, alt, group) {
        return if decimals == Some(0) { Draft::Invalid } else { Draft::Intermediate };
    }
    if !draft_body.contains(|c| is_decimal_sep(c, sep, alt, group))
        && matches!(strip_grouping_int(draft_body, group, false), GroupedInt::TrailingGroup)
    {
        return Draft::Intermediate;
    }
    let s = raw.trim();
    let Some(parsed) = parse_commit_number_with_sep(s, sep, alt, group) else {
        return Draft::Invalid;
    };
    if s.ends_with(|c| is_decimal_sep(c, sep, alt, group)) {
        return if decimals == Some(0) { Draft::Invalid } else { Draft::Intermediate };
    }
    Draft::Number(parsed)
}

/// Parses an ASCII decimal number (optional leading `+`/`-`, digits, optional single `.`, at
/// least one digit). Rejects `NaN`, `inf`, and alphabetic/exponent notation.
pub fn parse_commit_number(raw: &str) -> Option<f64> {
    parse_commit_number_with_sep(raw, '.', None, None)
}

fn parse_commit_number_with_sep(
    raw: &str,
    sep: char,
    alt: Option<char>,
    group: Option<char>,
) -> Option<f64> {
    let sep = sanitize_decimal_separator(sep);
    let alt = sanitize_opt_separator(alt);
    let group = effective_grouping(group, sep);
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (sign, body) = if let Some(rest) = s.strip_prefix('-') {
        ("-", rest)
    } else if let Some(rest) = s.strip_prefix('+') {
        ("+", rest)
    } else {
        ("", s)
    };
    let is_dec = |c: char| is_decimal_sep(c, sep, alt, group);
    let (int_part, frac_opt) = match body.split_once(is_dec) {
        Some((_, f)) if f.contains(is_dec) => return None,
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let frac = frac_opt.unwrap_or("");
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let int_digits = match strip_grouping_int(int_part, group, !frac.is_empty()) {
        GroupedInt::Digits(d) => d,
        GroupedInt::TrailingGroup | GroupedInt::Invalid => return None,
    };
    if int_digits.is_empty() && frac.is_empty() {
        return None;
    }
    let mut normalized = String::with_capacity(sign.len() + int_digits.len() + 1 + frac.len());
    normalized.push_str(sign);
    normalized.push_str(&int_digits);
    if !frac.is_empty() {
        normalized.push('.');
        normalized.push_str(frac);
    }
    normalized
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(normalize_zero)
}

fn fits_decimals_with_sep(
    raw: &str,
    decimals: Option<u8>,
    sep: char,
    alt: Option<char>,
    group: Option<char>,
) -> bool {
    let Some(d) = decimals else { return true };
    let sep = sanitize_decimal_separator(sep);
    let alt = sanitize_opt_separator(alt);
    let group = effective_grouping(group, sep);
    let s = raw.trim();
    if d == 0 {
        return !s.contains(|c| is_decimal_sep(c, sep, alt, group));
    }
    match s.split_once(|c| is_decimal_sep(c, sep, alt, group)) {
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
