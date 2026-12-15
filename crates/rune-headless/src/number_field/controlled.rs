//! Lazy-sync controlled value helpers for [`super::NumberField`].

use std::rc::Rc;

use super::NumberFieldState;
use super::codec::{NumberFieldCodec, project_f64};
use super::draft::DraftState;
use super::handles::NumberFieldLens;
use super::spec::{NumberFieldSpec, normalize_zero};

/// Canonical external value or text supplied via [`super::NumberField::controlled_value`] or
/// [`super::NumberField::controlled_text`].
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Controlled {
    Value(Option<f64>),
    Text(Option<String>),
}

/// Synchronizes `state` from `controlled` when the field is unfocused and not scrubbing, so
/// active editing drafts (while focused) and active or pending scrub gestures are never overwritten.
///
/// When `preserve_invalid` is `true` and `state` holds a preserved [`DraftState::Invalid`] draft,
/// the draft is kept across unfocused frames while `controlled` still matches the field's last
/// accepted `value`/`committed_text`; once the external controlled value changes, the field syncs
/// and settles to the new value.
pub(super) fn sync_if_idle(
    state: &mut NumberFieldState,
    controlled: &Controlled,
    spec: NumberFieldSpec,
    grouping: Option<char>,
    codec: Option<&dyn NumberFieldCodec>,
    preserve_invalid: bool,
) {
    if state.is_focused() || state.is_scrubbing() {
        return;
    }
    let finite = |val: &Option<f64>| val.filter(|v| v.is_finite()).map(normalize_zero);
    match (codec, controlled) {
        (None, Controlled::Value(val)) => {
            let norm = finite(val);
            if preserve_invalid && state.is_invalid() && state.value == norm {
                return;
            }
            let text = norm.map(|v| spec.format_with_grouping(v, grouping)).unwrap_or_default();
            if !in_sync(state, &text, norm.map(|_| text.as_str()), norm) {
                state.set_value_formatted(norm, text);
            }
        }
        (None, Controlled::Text(text)) => commit_text(state, text.as_deref(), preserve_invalid, |t| {
            t.and_then(|t| spec.effective_number_raw_with_grouping(t, None, grouping))
        }),
        (Some(c), Controlled::Text(t)) => {
            commit_text(state, t.as_deref(), preserve_invalid, |t| project_f64(c, t));
        }
        (Some(c), Controlled::Value(val)) => {
            let canonical = finite(val)
                .map(|v| c.from_f64(v).unwrap_or_else(|| spec.format_with_grouping(v, grouping)));
            commit_text(state, canonical.as_deref(), preserve_invalid, |t| project_f64(c, t));
        }
    }
}

/// Whether `s` shows `text`, has committed `committed` and holds `value`, with no pending draft.
fn in_sync(s: &NumberFieldState, text: &str, committed: Option<&str>, value: Option<f64>) -> bool {
    s.edit.text == text
        && s.committed_text.as_deref() == committed
        && s.value == value
        && matches!(s.draft, DraftState::Synced)
}

/// Commits non-empty `text` (else none) with the value `parse` gives it unless `state` has both
/// (or holds a preserved invalid draft whose accepted text/value still match).
fn commit_text(
    state: &mut NumberFieldState,
    text: Option<&str>,
    preserve_invalid: bool,
    parse: impl FnOnce(Option<&str>) -> Option<f64>,
) {
    let canonical = text.filter(|t| !t.is_empty());
    let value = parse(canonical);
    if preserve_invalid
        && state.is_invalid()
        && state.committed_text.as_deref() == canonical
        && state.value == value
    {
        return;
    }
    if !in_sync(state, canonical.unwrap_or(""), canonical, value) {
        state.set_committed_text(canonical, value);
    }
}

/// Wraps `lens` so accessing an unfocused, non-scrubbing [`NumberFieldState`] lazily syncs it
/// from `controlled` first. Returns `lens.clone()` unchanged when uncontrolled.
pub(super) fn synced_lens(
    lens: &NumberFieldLens,
    controlled: Option<&Controlled>,
    spec: NumberFieldSpec,
    grouping: Option<char>,
    codec: Option<&Rc<dyn NumberFieldCodec>>,
    preserve_invalid: bool,
) -> NumberFieldLens {
    if controlled.is_none() && (codec.is_some() || !spec.needs_pristine_sync(grouping)) {
        return lens.clone();
    }
    let ctrl = controlled.cloned();
    let fallible = lens.is_fallible();
    let lens = lens.clone();
    let codec = codec.cloned();
    NumberFieldLens::from_erased_opt(move |s| {
        let nf = lens.try_call(s)?;
        if let Some(c) = &ctrl {
            sync_if_idle(nf, c, spec, grouping, codec.as_deref(), preserve_invalid);
        } else if codec.is_none() {
            spec.sync_pristine_with_grouping(nf, grouping);
        }
        Some(nf)
    })
    .with_fallible(fallible)
}
