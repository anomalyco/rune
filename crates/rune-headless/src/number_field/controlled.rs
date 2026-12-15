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

impl Controlled {
    fn normalized(&self) -> Self {
        match self {
            Controlled::Value(val) => {
                Controlled::Value(val.filter(|v| v.is_finite()).map(normalize_zero))
            }
            Controlled::Text(text) => {
                Controlled::Text(text.as_deref().filter(|t| !t.is_empty()).map(str::to_owned))
            }
        }
    }
}

/// Synchronizes `state` from `controlled` when the field is unfocused and not scrubbing, so
/// active editing drafts (while focused) and active or pending scrub gestures are never overwritten.
///
/// When `preserve_invalid` is `true` and `state` holds a preserved [`DraftState::Invalid`] draft,
/// the draft is kept across unfocused frames while `controlled` still matches the last-seen
/// external controlled baseline (`state.last_controlled`, falling back to `state.value` /
/// `state.committed_text` before the first sync); once the external controlled value actually
/// changes, the field syncs and settles to the new value.
pub(super) fn sync_if_idle(
    state: &mut NumberFieldState,
    controlled: &Controlled,
    spec: NumberFieldSpec,
    grouping: Option<char>,
    codec: Option<&dyn NumberFieldCodec>,
    preserve_invalid: bool,
) {
    let norm_ctrl = controlled.normalized();
    if state.is_focused() || state.is_scrubbing() {
        if state.last_controlled.is_none() {
            state.last_controlled = Some(norm_ctrl);
        }
        return;
    }
    if preserve_invalid
        && state.is_invalid()
        && state.last_controlled.as_ref() == Some(&norm_ctrl)
    {
        return;
    }
    match (codec, &norm_ctrl) {
        (None, Controlled::Value(val)) => {
            let norm = *val;
            if preserve_invalid
                && state.is_invalid()
                && state.last_controlled.is_none()
                && state.value == norm
            {
                state.last_controlled = Some(norm_ctrl);
                return;
            }
            let text = norm.map(|v| spec.format_with_grouping(v, grouping)).unwrap_or_default();
            if !in_sync(state, &text, norm.map(|_| text.as_str()), norm) {
                state.set_value_formatted(norm, text);
            }
        }
        (None, Controlled::Text(text)) => {
            commit_text(state, text.as_deref(), preserve_invalid, |t| {
                t.and_then(|t| spec.effective_number_raw_with_grouping(t, None, grouping))
            });
        }
        (Some(c), Controlled::Text(t)) => {
            commit_text(state, t.as_deref(), preserve_invalid, |t| project_f64(c, t));
        }
        (Some(c), Controlled::Value(val)) => {
            let canonical = val
                .map(|v| c.from_f64(v).unwrap_or_else(|| spec.format_with_grouping(v, grouping)));
            commit_text(state, canonical.as_deref(), preserve_invalid, |t| project_f64(c, t));
        }
    }
    state.last_controlled = Some(norm_ctrl);
}

/// Whether `s` shows `text`, has committed `committed` and holds `value`, with no pending draft.
fn in_sync(s: &NumberFieldState, text: &str, committed: Option<&str>, value: Option<f64>) -> bool {
    s.edit.text == text
        && s.committed_text.as_deref() == committed
        && s.value == value
        && matches!(s.draft, DraftState::Synced)
}

/// Commits non-empty `text` (else none) with the value `parse` gives it unless `state` has both
/// (or holds a preserved invalid draft before the first baseline sync whose accepted text/value
/// still match).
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
        && state.last_controlled.is_none()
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
