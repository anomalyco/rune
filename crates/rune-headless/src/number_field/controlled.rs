//! Lazy-sync controlled value helpers for [`super::NumberField`].

use std::rc::Rc;

use super::NumberFieldState;
use super::codec::{self, NumberFieldCodec};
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

/// Synchronizes `state` from `controlled` when the field is unfocused and not scrubbing.
///
/// Active editing drafts (while focused) and active or pending scrub gestures are never
/// overwritten.
pub(super) fn sync_if_idle(
    state: &mut NumberFieldState,
    controlled: &Controlled,
    spec: NumberFieldSpec,
    codec: Option<&dyn NumberFieldCodec>,
) {
    if state.is_focused() || state.is_scrubbing() {
        return;
    }
    match (codec, controlled) {
        (None, Controlled::Value(val)) => {
            let norm = val.filter(|v| v.is_finite()).map(normalize_zero);
            let text = norm.map(|v| spec.format(v)).unwrap_or_default();
            let committed = norm.map(|_| text.as_str());
            if state.value == norm
                && state.edit.text == text
                && state.committed_text.as_deref() == committed
                && matches!(state.draft, DraftState::Synced)
            {
                return;
            }
            state.set_value_formatted(norm, text);
        }
        (None, Controlled::Text(opt_text)) => {
            let canonical = opt_text.as_deref().filter(|t| !t.is_empty());
            let display = canonical.unwrap_or("");
            let parsed = canonical.and_then(|t| spec.effective_number_raw(t, None));
            if state.edit.text == display
                && state.committed_text.as_deref() == canonical
                && state.value == parsed
                && matches!(state.draft, DraftState::Synced)
            {
                return;
            }
            state.set_committed_text(canonical, parsed);
        }
        (Some(c), Controlled::Text(opt_text)) => {
            let canonical = opt_text.as_deref().filter(|t| !t.is_empty());
            let display = canonical.unwrap_or("");
            let approx = codec::project_f64(c, canonical);
            if state.edit.text == display
                && state.committed_text.as_deref() == canonical
                && state.value == approx
                && matches!(state.draft, DraftState::Synced)
            {
                return;
            }
            state.set_committed_text(canonical, approx);
        }
        (Some(c), Controlled::Value(val)) => {
            let norm = val.filter(|v| v.is_finite()).map(normalize_zero);
            let canonical = norm.map(|v| c.from_f64(v).unwrap_or_else(|| spec.format(v)));
            let canonical_ref = canonical.as_deref().filter(|t| !t.is_empty());
            let display = canonical_ref.unwrap_or("");
            let approx = codec::project_f64(c, canonical_ref);
            if state.edit.text == display
                && state.committed_text.as_deref() == canonical_ref
                && state.value == approx
                && matches!(state.draft, DraftState::Synced)
            {
                return;
            }
            state.set_committed_text(canonical_ref, approx);
        }
    }
}

/// Wraps `lens` so accessing an unfocused, non-scrubbing [`NumberFieldState`] lazily syncs it
/// from `controlled` first. Returns `lens.clone()` unchanged when uncontrolled.
pub(super) fn synced_lens(
    lens: &NumberFieldLens,
    controlled: Option<&Controlled>,
    spec: NumberFieldSpec,
    codec: Option<&Rc<dyn NumberFieldCodec>>,
) -> NumberFieldLens {
    let Some(ctrl) = controlled.cloned() else {
        return lens.clone();
    };
    let lens = lens.clone();
    let codec = codec.cloned();
    NumberFieldLens::from_erased(move |s| {
        let nf = lens.call(s);
        sync_if_idle(nf, &ctrl, spec, codec.as_deref());
        nf
    })
}
