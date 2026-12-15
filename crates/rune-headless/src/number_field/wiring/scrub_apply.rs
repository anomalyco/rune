//! Scrub effect application helpers for [`super::NumberFieldWiring`].

use rune::{StateAccess, Tx};
use rune::machine::Effects;

use super::super::NumberFieldState;
use super::super::codec::{self, NumberFieldCodec};
use super::super::handles::{Callbacks, NumberFieldLens};
use super::super::scrub::{CodecScrubEffect, ScrubEffect, ScrubPhase};
use super::super::spec::NumberFieldSpec;

fn focus_input_end(nf: &mut NumberFieldState) {
    if !nf.edit.focused {
        nf.edit.focused = true;
        let end = nf.edit.text.len();
        nf.edit.set_caret(end);
    }
}

pub(super) fn apply_scrub_effects(
    mut state: StateAccess<'_>,
    tx: &mut Tx,
    lens: &NumberFieldLens,
    spec: NumberFieldSpec,
    group: Option<char>,
    cbs: &Callbacks,
    effects: Effects<ScrubEffect>,
) {
    if effects.is_empty() {
        tx.live_only();
        return;
    }
    for effect in effects {
        match effect {
            ScrubEffect::Began(start) => {
                if cbs.has_scrub() {
                    let start_text = spec.format_with_grouping(start, group);
                    cbs.emit_scrub(
                        state.reborrow(),
                        Some(start),
                        Some(start_text.as_str()),
                        ScrubPhase::Began,
                        tx,
                    );
                }
            }
            ScrubEffect::Changed(value) => {
                let text = {
                    let Some(nf) = lens.try_call(state.reborrow()) else {
                        return;
                    };
                    spec.apply_scrub_with_grouping(nf, value, group);
                    nf.committed_text.clone()
                };
                if cbs.has_scrub() {
                    cbs.emit_scrub(
                        state.reborrow(),
                        Some(value),
                        text.as_deref(),
                        ScrubPhase::Changed,
                        tx,
                    );
                } else {
                    cbs.emit_change(state.reborrow(), Some(value), text.as_deref(), tx);
                }
            }
            ScrubEffect::Ended(value) => {
                let (committed, text) = {
                    let Some(nf) = lens.try_call(state.reborrow()) else {
                        return;
                    };
                    (nf.value, nf.committed_text.clone())
                };
                if cbs.has_scrub() {
                    let fallback;
                    let t = match text.as_deref() {
                        Some(s) => Some(s),
                        None => {
                            fallback = spec.format_with_grouping(value, group);
                            Some(fallback.as_str())
                        }
                    };
                    cbs.emit_scrub(state.reborrow(), Some(value), t, ScrubPhase::Ended, tx);
                } else {
                    cbs.emit_commit(state.reborrow(), committed, text.as_deref(), tx);
                }
            }
            ScrubEffect::Cancelled { start_numeric, restore_value, restore_text, changed } => {
                let restored_text = {
                    let Some(nf) = lens.try_call(state.reborrow()) else {
                        return;
                    };
                    spec.restore_scrub_with_grouping(nf, restore_value, restore_text, group);
                    nf.committed_text.clone()
                };
                if cbs.has_scrub() {
                    cbs.emit_scrub(
                        state.reborrow(),
                        Some(start_numeric),
                        restored_text.as_deref(),
                        ScrubPhase::Cancelled,
                        tx,
                    );
                } else if changed {
                    cbs.emit_change(
                        state.reborrow(),
                        restore_value,
                        restored_text.as_deref(),
                        tx,
                    );
                }
            }
            ScrubEffect::FocusInput => {
                let Some(nf) = lens.try_call(state.reborrow()) else {
                    return;
                };
                focus_input_end(nf);
            }
        }
    }
}

pub(super) fn apply_codec_scrub_effects(
    mut state: StateAccess<'_>,
    tx: &mut Tx,
    lens: &NumberFieldLens,
    codec: &dyn NumberFieldCodec,
    cbs: &Callbacks,
    effects: Effects<CodecScrubEffect>,
) {
    if effects.is_empty() {
        tx.live_only();
        return;
    }
    for effect in effects {
        match effect {
            CodecScrubEffect::Began(start_text) => {
                if cbs.has_scrub() {
                    let approx = codec::project_f64(codec, start_text.as_deref());
                    cbs.emit_scrub(
                        state.reborrow(),
                        approx,
                        start_text.as_deref(),
                        ScrubPhase::Began,
                        tx,
                    );
                }
            }
            CodecScrubEffect::Changed(text) => {
                let approx = {
                    let Some(nf) = lens.try_call(state.reborrow()) else {
                        return;
                    };
                    codec::apply_codec_scrub(codec, nf, text.clone())
                };
                if cbs.has_scrub() {
                    cbs.emit_scrub(
                        state.reborrow(),
                        approx,
                        text.as_deref(),
                        ScrubPhase::Changed,
                        tx,
                    );
                } else {
                    cbs.emit_change(state.reborrow(), approx, text.as_deref(), tx);
                }
            }
            CodecScrubEffect::Ended(text) => {
                let (committed_val, committed_text) = {
                    let Some(nf) = lens.try_call(state.reborrow()) else {
                        return;
                    };
                    (nf.value, nf.committed_text.clone())
                };
                if cbs.has_scrub() {
                    let approx = codec::project_f64(codec, text.as_deref());
                    cbs.emit_scrub(
                        state.reborrow(),
                        approx,
                        text.as_deref(),
                        ScrubPhase::Ended,
                        tx,
                    );
                } else {
                    cbs.emit_commit(
                        state.reborrow(),
                        committed_val,
                        committed_text.as_deref(),
                        tx,
                    );
                }
            }
            CodecScrubEffect::Cancelled { restore_committed, restore_value, changed } => {
                {
                    let Some(nf) = lens.try_call(state.reborrow()) else {
                        return;
                    };
                    codec::restore_codec_scrub(nf, restore_committed.clone(), restore_value);
                }
                if cbs.has_scrub() {
                    cbs.emit_scrub(
                        state.reborrow(),
                        restore_value,
                        restore_committed.as_deref(),
                        ScrubPhase::Cancelled,
                        tx,
                    );
                } else if changed {
                    cbs.emit_change(
                        state.reborrow(),
                        restore_value,
                        restore_committed.as_deref(),
                        tx,
                    );
                }
            }
            CodecScrubEffect::FocusInput => {
                let Some(nf) = lens.try_call(state.reborrow()) else {
                    return;
                };
                focus_input_end(nf);
            }
        }
    }
}
