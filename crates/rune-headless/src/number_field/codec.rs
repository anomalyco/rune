//! Non-generic value codec ([`NumberFieldCodec`]) and state-transition helpers for
//! [`super::NumberField`]. Built-in exact codecs live in [`super::Int64Codec`],
//! [`super::Uint64Codec`], and [`super::FixedDecimalCodec`].
//!
//! When a codec is installed on a [`super::NumberField`], [`super::NumberFieldState::committed_text`]
//! is the authoritative accepted value (distinct from the live editor buffer while typing).
//! [`super::NumberFieldState::value`] holds an optional lossy `f64` projection used only for
//! accessibility `range_value`, while bounds (`at_min`/`at_max`), live draft classification,
//! commit clamping/formatting, and discrete stepping all delegate to the codec.

use std::borrow::Cow;
use std::rc::Rc;

use super::NumberFieldState;
use super::draft::{self, DraftEvent, DraftState};
use super::spec::normalize_zero;

/// Classification of the live text buffer returned by [`NumberFieldCodec::parse_draft`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodecDraft {
    /// Empty or whitespace-only text.
    ///
    /// Accepted as `None` when [`NumberFieldCodec::allow_empty`] is `true`, or marked invalid
    /// while typing when `false`.
    Empty,
    /// Valid in-progress prefix or trailing separator such as `"-"`, `"+"`, `"."`, or `"1."`.
    ///
    /// Keeps the field valid while typing without changing
    /// [`NumberFieldState::committed_text`].
    Intermediate,
    /// Complete, valid, in-bounds value carrying its canonical committed text representation.
    ///
    /// Updates [`NumberFieldState::committed_text`] without overwriting the user's live editor
    /// buffer while typing.
    Valid(String),
    /// Unparseable, excess-precision, or out-of-bounds text.
    ///
    /// Marks the field invalid while typing without changing
    /// [`NumberFieldState::committed_text`].
    Invalid,
}

/// Result of committing a codec-backed draft on Enter or blur.
#[derive(Clone, Debug, PartialEq)]
pub struct CodecCommitOutcome {
    /// `Some(next)` when the authoritative committed canonical text changed.
    pub changed_text: Option<Option<String>>,
    /// `Some(next)` when commit callbacks should fire.
    pub committed_text: Option<Option<String>>,
    /// Lossy `f64` projection of the resulting committed value (when available and finite).
    pub approx_value: Option<f64>,
}

/// Non-generic codec/adapter owning parsing, live draft classification, commit formatting,
/// bounds, and discrete stepping for exact (non-`f64`) values on [`super::NumberField`].
///
/// When installed via [`super::NumberField::codec`], the codec takes precedence over `min`,
/// `max`, `step`, `page_step`, `decimals`, `fixed_decimals`, `allow_empty`, and
/// `decimal_separator` on the builder.
pub trait NumberFieldCodec {
    /// Classifies the live editor text while the user is typing.
    fn parse_draft(&self, text: &str) -> CodecDraft;

    /// Normalizes, clamps, rounds, and formats `text` on commit (Enter or blur), or falls back
    /// to `previous` when `text` is unparseable (or empty while [`Self::allow_empty`] is `false`).
    ///
    /// Returning `None` commits an empty field (`committed_text() == None`).
    fn commit(&self, text: &str, previous: Option<&str>) -> Option<String>;

    /// Steps `current` (`None` when the field is empty) by `steps` whole discrete increments
    /// (positive to increment, negative to decrement), returning the new clamped canonical text.
    fn step(&self, current: Option<&str>, steps: i64) -> Option<String>;

    /// Whether clearing the field yields `None` instead of marking the draft invalid and
    /// reverting on commit (default `true`).
    fn allow_empty(&self) -> bool {
        true
    }

    /// Number of discrete steps moved by `PageUp` / `PageDown` (default `10`).
    fn page_steps(&self) -> i64 {
        10
    }

    /// Returns `true` when `current` is at or below the codec's minimum bound.
    fn at_min(&self, current: Option<&str>) -> bool {
        let _ = current;
        false
    }

    /// Returns `true` when `current` is at or above the codec's maximum bound.
    fn at_max(&self, current: Option<&str>) -> bool {
        let _ = current;
        false
    }

    /// Optional lossy `f64` projection of canonical `text` used for accessibility `range_value`
    /// and [`NumberFieldState::value`]. Non-finite results are ignored.
    fn to_f64(&self, text: &str) -> Option<f64> {
        let _ = text;
        None
    }

    /// Optional lossy `(min, max)` projection used for accessibility `range_value`. Both bounds
    /// must be finite and ordered (`min <= max`) to emit numeric ARIA bounds.
    fn range_f64(&self) -> Option<(f64, f64)> {
        None
    }

    /// Optional lossy single-step projection used for accessibility `range_step`.
    fn step_f64(&self) -> Option<f64> {
        None
    }

    /// Optional conversion from an assistive numeric `SetValue` (`ActionData::NumericValue`) into
    /// clamped canonical text. Defaults to `None` (no lossy writes unless opted in).
    fn from_f64(&self, value: f64) -> Option<String> {
        let _ = value;
        None
    }
}

impl<T: NumberFieldCodec + ?Sized> NumberFieldCodec for Rc<T> {
    fn parse_draft(&self, text: &str) -> CodecDraft {
        (**self).parse_draft(text)
    }

    fn commit(&self, text: &str, previous: Option<&str>) -> Option<String> {
        (**self).commit(text, previous)
    }

    fn step(&self, current: Option<&str>, steps: i64) -> Option<String> {
        (**self).step(current, steps)
    }

    fn allow_empty(&self) -> bool {
        (**self).allow_empty()
    }

    fn page_steps(&self) -> i64 {
        (**self).page_steps()
    }

    fn at_min(&self, current: Option<&str>) -> bool {
        (**self).at_min(current)
    }

    fn at_max(&self, current: Option<&str>) -> bool {
        (**self).at_max(current)
    }

    fn to_f64(&self, text: &str) -> Option<f64> {
        (**self).to_f64(text)
    }

    fn range_f64(&self) -> Option<(f64, f64)> {
        (**self).range_f64()
    }

    fn step_f64(&self) -> Option<f64> {
        (**self).step_f64()
    }

    fn from_f64(&self, value: f64) -> Option<String> {
        (**self).from_f64(value)
    }
}

pub(super) fn project_f64(codec: &dyn NumberFieldCodec, text: Option<&str>) -> Option<f64> {
    text.and_then(|t| codec.to_f64(t)).filter(|v| v.is_finite()).map(normalize_zero)
}

pub(super) fn effective_codec_text<'a>(
    codec: &dyn NumberFieldCodec,
    state: &'a NumberFieldState,
) -> Option<Cow<'a, str>> {
    let matches_committed = match &state.committed_text {
        Some(c) => state.edit.text == *c,
        None => state.edit.text.is_empty(),
    };
    if state.draft == DraftState::Synced && matches_committed {
        return state.committed_text.as_deref().map(Cow::Borrowed);
    }
    effective_codec_text_raw(codec, &state.edit.text, state.committed_text.as_deref())
        .map(Cow::Owned)
}

pub(super) fn effective_codec_text_raw(
    codec: &dyn NumberFieldCodec,
    live_text: &str,
    committed: Option<&str>,
) -> Option<String> {
    let matches_committed = match committed {
        Some(c) => live_text == c,
        None => live_text.is_empty(),
    };
    if matches_committed {
        return committed.map(str::to_owned);
    }
    codec.commit(live_text, committed)
}

/// Processes a live text edit in codec mode without overwriting the user's in-progress buffer.
///
/// Returns `Some((next_text, approx_value))` when [`NumberFieldState::committed_text`] changed.
pub fn apply_codec_input_change(
    codec: &dyn NumberFieldCodec,
    state: &mut NumberFieldState,
) -> Option<(Option<String>, Option<f64>)> {
    let (invalid, changed) = match codec.parse_draft(&state.edit.text) {
        CodecDraft::Empty if codec.allow_empty() => {
            let was_some = state.committed_text.take().is_some();
            state.value = None;
            (false, was_some.then_some((None, None)))
        }
        CodecDraft::Empty => (true, None),
        CodecDraft::Intermediate => (false, None),
        CodecDraft::Valid(canon) => {
            let changed = state.committed_text.as_deref() != Some(canon.as_str());
            let approx = project_f64(codec, Some(&canon));
            state.value = approx;
            if changed {
                state.committed_text = Some(canon.clone());
                (false, Some((Some(canon), approx)))
            } else {
                (false, None)
            }
        }
        CodecDraft::Invalid => (true, None),
    };
    draft::step(&mut state.draft, DraftEvent::Edited { invalid });
    changed
}

/// Commits the current draft in codec mode (on Enter with `force = true`, or blur after editing
/// with `force = false`).
pub fn commit_codec(
    codec: &dyn NumberFieldCodec,
    state: &mut NumberFieldState,
    force: bool,
) -> CodecCommitOutcome {
    commit_codec_with_options(codec, state, force, false)
}

/// Commits the current draft in codec mode, optionally preserving invalid, disallowed-empty,
/// out-of-bounds, excess-decimals, or non-committable intermediate drafts untouched with
/// [`DraftState::Invalid`].
pub(super) fn commit_codec_with_options(
    codec: &dyn NumberFieldCodec,
    state: &mut NumberFieldState,
    force: bool,
    preserve_invalid: bool,
) -> CodecCommitOutcome {
    if draft::step(&mut state.draft, DraftEvent::CommitAsked { force }).is_empty() {
        return CodecCommitOutcome {
            changed_text: None,
            committed_text: None,
            approx_value: state.value,
        };
    }
    if preserve_invalid {
        let invalid_on_commit = match codec.parse_draft(&state.edit.text) {
            CodecDraft::Empty => !codec.allow_empty(),
            CodecDraft::Valid(_) => false,
            CodecDraft::Invalid => true,
            CodecDraft::Intermediate => match codec.commit(&state.edit.text, None) {
                None => true,
                Some(_) => {
                    let trimmed = state.edit.text.trim();
                    let mut chars = trimmed.chars();
                    match chars.next_back() {
                        Some(c) if !c.is_ascii_digit() && !chars.as_str().is_empty() => {
                            matches!(codec.parse_draft(chars.as_str()), CodecDraft::Invalid)
                        }
                        _ => false,
                    }
                }
            },
        };
        if invalid_on_commit {
            draft::step(&mut state.draft, DraftEvent::Edited { invalid: true });
            return CodecCommitOutcome {
                changed_text: None,
                committed_text: None,
                approx_value: state.value,
            };
        }
    }
    let next = codec.commit(&state.edit.text, state.committed_text.as_deref());
    let display = next.as_deref().unwrap_or("");
    if state.edit.text != display {
        state.edit.replace_text(display.to_owned());
    }
    let changed = (state.committed_text != next).then(|| next.clone());
    let approx = project_f64(codec, next.as_deref());
    state.committed_text.clone_from(&next);
    state.value = approx;
    draft::step(&mut state.draft, DraftEvent::Settled);
    CodecCommitOutcome { changed_text: changed, committed_text: Some(next), approx_value: approx }
}

/// Reverts an uncommitted/invalid live draft back to [`NumberFieldState::committed_text`] and
/// settles [`DraftState`] without firing commit callbacks (used on `Escape` while editing).
pub(super) fn cancel_codec_draft(state: &mut NumberFieldState) -> bool {
    if state.draft == DraftState::Synced {
        return false;
    }
    let display = state.committed_text.as_deref().unwrap_or("");
    if state.edit.text != display {
        state.edit.replace_text(display.to_owned());
    }
    draft::step(&mut state.draft, DraftEvent::Settled);
    true
}

/// Steps a codec-backed [`NumberFieldState`] by `delta` (`±1` single steps, `±10` page steps via
/// [`NumberFieldCodec::page_steps`]).
///
/// Returns `(changed_text, committed_text, approx_value)`.
pub fn step_codec_by(
    codec: &dyn NumberFieldCodec,
    state: &mut NumberFieldState,
    delta: i32,
) -> (Option<Option<String>>, Option<String>, Option<f64>) {
    let steps = match delta {
        10 => codec.page_steps().max(1),
        -10 => codec.page_steps().max(1).saturating_neg(),
        d => i64::from(d),
    };
    let base = effective_codec_text(codec, state);
    let next = codec.step(base.as_deref(), steps).or_else(|| base.map(Cow::into_owned));
    let display = next.as_deref().unwrap_or("");
    if state.edit.text != display {
        state.edit.replace_text(display.to_owned());
    }
    let changed = (state.committed_text != next).then(|| next.clone());
    let approx = project_f64(codec, next.as_deref());
    state.committed_text.clone_from(&next);
    state.value = approx;
    draft::step(&mut state.draft, DraftEvent::Settled);
    (changed, next, approx)
}

/// Applies an assistive numeric `SetValue` (`ActionData::NumericValue`) in codec mode when
/// [`NumberFieldCodec::from_f64`] supports it.
pub fn set_codec_numeric(
    codec: &dyn NumberFieldCodec,
    state: &mut NumberFieldState,
    target: f64,
) -> Option<(Option<Option<String>>, Option<String>, Option<f64>)> {
    if !target.is_finite() {
        return None;
    }
    let next = codec.from_f64(target)?;
    if state.edit.text != next {
        state.edit.replace_text(next.clone());
    }
    let next_opt = Some(next);
    let changed = (state.committed_text != next_opt).then(|| next_opt.clone());
    let approx = project_f64(codec, next_opt.as_deref());
    state.committed_text.clone_from(&next_opt);
    state.value = approx;
    draft::step(&mut state.draft, DraftEvent::Settled);
    Some((changed, next_opt, approx))
}

/// Applies a scrubbed canonical text value to `state`, updating `committed_text`, the lossy
/// `value` projection, and editor text, and settling any draft error.
pub fn apply_codec_scrub(
    codec: &dyn NumberFieldCodec,
    state: &mut NumberFieldState,
    text: Option<String>,
) -> Option<f64> {
    let display = text.as_deref().unwrap_or("");
    if state.edit.text != display {
        state.edit.replace_text(display.to_owned());
    }
    let approx = project_f64(codec, text.as_deref());
    state.committed_text = text;
    state.value = approx;
    draft::step(&mut state.draft, DraftEvent::Settled);
    approx
}

/// Restores the captured pre-scrub committed canonical text and lossy `f64` projection after an
/// Escape cancellation without reformatting through `f64`.
pub fn restore_codec_scrub(
    state: &mut NumberFieldState,
    committed_text: Option<String>,
    approx_value: Option<f64>,
) {
    let display = committed_text.as_deref().unwrap_or("");
    if state.edit.text != display {
        state.edit.replace_text(display.to_owned());
    }
    state.value = if committed_text.is_some() {
        approx_value.filter(|v| v.is_finite()).map(normalize_zero)
    } else {
        None
    };
    state.committed_text = committed_text;
    draft::step(&mut state.draft, DraftEvent::Settled);
}
