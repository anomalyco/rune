//! Slot-binding helper ([`NumberFieldWiring`]) for [`super::NumberField`], built on `rune`'s
//! single-`Rc` handler handles.

use std::rc::Rc;

use rune::machine::Effects;
use rune::{
    BoolHandler, Cursor, DragHandler, El, Key, KeyHandler, Mods, Phase, PointerHandler,
    StateAccess, StepHandler, TextEdit, Tx, TxHandler, ValueHandler,
};

use super::NumberFieldState;
use super::codec::{self, NumberFieldCodec};
use super::controlled::{self, Controlled};
use super::handles::{
    Callbacks, NumberFieldLens, NumberFieldScrubHandler, NumberFieldScrubTextHandler,
    NumberFieldTextHandler, NumberFieldValueHandler,
};
use super::scrub::{
    self, CodecScrubContext, CodecScrubEffect, ScrubContext, ScrubEffect, ScrubEvent, ScrubPhase,
};
use super::spec::NumberFieldSpec;

/// Resolved headless wiring for attaching `role="spinbutton"` semantics, stepping, commit, and
/// pointer-scrub handlers onto caller-arranged [`El`] slots.
pub struct NumberFieldWiring {
    pub(super) spec: NumberFieldSpec,
    pub(super) grouping_separator: Option<char>,
    pub(super) codec: Option<Rc<dyn NumberFieldCodec>>,
    pub(super) display_edit: TextEdit,
    pub(super) controlled: Option<Controlled>,
    pub(super) select_all_on_focus: Option<bool>,
    pub(super) value: Option<f64>,
    pub(super) a11y_bounds: Option<(f64, f64)>,
    pub(super) a11y_step: Option<f64>,
    pub(super) at_min: bool,
    pub(super) at_max: bool,
    pub(super) invalid: bool,
    pub(super) read_only: bool,
    pub(super) disabled: bool,
    pub(super) scrub: bool,
    pub(super) scrub_rate: f32,
    pub(super) label: Option<String>,
    pub(super) placeholder: Option<String>,
    pub(super) description: Option<String>,
    pub(super) lens: Option<NumberFieldLens>,
    pub(super) on_change: Option<NumberFieldValueHandler>,
    pub(super) on_change_text: Option<NumberFieldTextHandler>,
    pub(super) on_commit: Option<NumberFieldValueHandler>,
    pub(super) on_commit_text: Option<NumberFieldTextHandler>,
    pub(super) on_scrub: Option<NumberFieldScrubHandler>,
    pub(super) on_scrub_text: Option<NumberFieldScrubTextHandler>,
    pub(super) on_focus_change: Option<BoolHandler>,
    pub(super) on_key: Option<KeyHandler>,
}

impl NumberFieldWiring {
    fn callbacks(&self, lens: &NumberFieldLens) -> Callbacks {
        Callbacks {
            lens: lens.clone(),
            on_change: self.on_change.clone(),
            on_change_text: self.on_change_text.clone(),
            on_commit: self.on_commit.clone(),
            on_commit_text: self.on_commit_text.clone(),
            on_scrub: self.on_scrub.clone(),
            on_scrub_text: self.on_scrub_text.clone(),
        }
    }

    /// Returns the normalized [`NumberFieldSpec`].
    pub fn spec(&self) -> NumberFieldSpec {
        self.spec
    }

    /// Returns the configured optional thousands-grouping separator.
    pub fn grouping_separator(&self) -> Option<char> {
        self.grouping_separator
    }

    /// Resolved [`TextEdit`] snapshot to pass into `text_input(...)` (reflects
    /// `controlled_value` / `controlled_text` while unfocused and not scrubbing).
    pub fn display_edit(&self) -> &TextEdit {
        &self.display_edit
    }

    /// Returns whether a custom [`NumberFieldCodec`] is active on this field.
    pub fn has_codec(&self) -> bool {
        self.codec.is_some()
    }

    /// Returns whether the field is disabled.
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// Returns whether the field is read-only.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Returns whether the field should be marked invalid (`(explicit || draft.is_invalid()) && !disabled`).
    pub fn is_invalid(&self) -> bool {
        self.invalid
    }

    /// Returns whether the decrement control should be disabled (`disabled || read_only || at_min`).
    pub fn decrement_disabled(&self) -> bool {
        self.disabled || self.read_only || self.at_min
    }

    /// Returns whether the increment control should be disabled (`disabled || read_only || at_max`).
    pub fn increment_disabled(&self) -> bool {
        self.disabled || self.read_only || self.at_max
    }

    /// Returns whether scrubbing is active (`scrub && !disabled && !read_only && lens.is_some()`).
    pub fn scrub_active(&self) -> bool {
        self.scrub && !self.disabled && !self.read_only && self.lens.is_some()
    }

    /// Returns the normalized scrub rate in window points per `step`.
    pub fn scrub_rate(&self) -> f32 {
        self.scrub_rate
    }

    /// Decorates the inner text input [`El`] with `role="spinbutton"`, ARIA range/label/state
    /// attributes, and (when enabled and bound) editing, commit, step, and a11y `SetValue`
    /// handlers.
    pub fn bind_input(&self, mut e: El) -> El {
        e = e.role("spinbutton");
        if let Some(name) = self
            .label
            .as_deref()
            .filter(|l| !l.is_empty())
            .or_else(|| self.placeholder.as_deref().filter(|p| !p.is_empty()))
        {
            e = e.label(name);
        }
        if let Some(desc) = &self.description {
            e = e.description(desc.clone());
        }
        e = e.disabled(self.disabled).invalid(self.invalid).read_only(self.read_only);
        if let Some(on) = self.select_all_on_focus {
            e = e.select_all_on_focus(on);
        }
        if let (Some(v), Some((min, max))) = (self.value, self.a11y_bounds) {
            e = e.range_value(v, min, max);
            if let Some(step) = self.a11y_step {
                e = e.range_step(step);
            }
        }
        if self.disabled {
            return e;
        }
        if let Some(f) = &self.on_focus_change {
            let handler = match &self.lens {
                Some(lens) if lens.is_fallible() => {
                    let (lens, f) = (lens.clone(), f.clone());
                    BoolHandler::from_erased(move |mut s, focused, tx| {
                        if lens.try_call(s.reborrow()).is_some() {
                            f.call(s, focused, tx);
                        }
                    })
                }
                _ => f.clone(),
            };
            e = e.on_focus_change_handler(handler);
        }
        if let Some(f) = &self.on_key {
            e = e.on_input_key_handler(f.clone());
        }
        let Some(lens) = &self.lens else {
            return e;
        };
        let synced = controlled::synced_lens(
            lens,
            self.controlled.as_ref(),
            self.spec,
            self.grouping_separator,
            self.codec.as_ref(),
        );
        e = e.on_edit_handler(synced.to_edit_lens());
        if self.read_only {
            return e;
        }
        let cbs = self.callbacks(lens);
        if let Some(codec) = &self.codec {
            return bind_codec_input(e, lens, &synced, codec, &cbs);
        }
        bind_f64_input(e, lens, &synced, self.spec, self.grouping_separator, &cbs)
    }

    /// Decorates a decrement stepper button (`delta = -1`, accessible label `"Decrement"`).
    pub fn bind_decrement(&self, e: El) -> El {
        self.bind_stepper(e, "Decrement", -1, self.decrement_disabled())
    }

    /// Decorates an increment stepper button (`delta = 1`, accessible label `"Increment"`).
    pub fn bind_increment(&self, e: El) -> El {
        self.bind_stepper(e, "Increment", 1, self.increment_disabled())
    }

    /// Decorates a stepper button with `role="button"`, accessible label, focus preservation,
    /// `disabled`, and press-to-step handling when enabled.
    pub fn bind_stepper(&self, mut e: El, label: &'static str, delta: i32, disabled: bool) -> El {
        e = e
            .role("button")
            .label(label)
            .focusable(false)
            .preserve_focus_on_press(true)
            .disabled(disabled);
        if disabled {
            return e;
        }
        let Some(lens) = &self.lens else {
            return e;
        };
        let synced = controlled::synced_lens(
            lens,
            self.controlled.as_ref(),
            self.spec,
            self.grouping_separator,
            self.codec.as_ref(),
        );
        let cbs = self.callbacks(lens);
        if let Some(codec) = &self.codec {
            let (lens, codec) = (synced, Rc::clone(codec));
            return e.on_press(TxHandler::from_erased(move |mut s, tx| {
                let (changed, committed, approx) = {
                    let Some(nf) = lens.try_call(s.reborrow()) else {
                        return;
                    };
                    codec::step_codec_by(codec.as_ref(), nf, delta)
                };
                if let Some(t) = changed
                    && !cbs.emit_change(s.reborrow(), approx, t.as_deref(), tx)
                {
                    return;
                }
                cbs.emit_commit(s, approx, committed.as_deref(), tx);
            }));
        }
        let (lens, spec, group) = (synced, self.spec, self.grouping_separator);
        e.on_press(TxHandler::from_erased(move |mut s, tx| {
            let (changed, committed, text) = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                let (ch, com) = spec.step_by_with_grouping(nf, delta, group);
                (ch, com, nf.committed_text.clone())
            };
            if let Some(v) = changed
                && !cbs.emit_change(s.reborrow(), v, text.as_deref(), tx)
            {
                return;
            }
            cbs.emit_commit(s, committed, text.as_deref(), tx);
        }))
    }

    /// Decorates a scrub handle (prefix, overlay cover, or suffix) with `Cursor::ResizeEw`,
    /// horizontal touch drag lock, focus preservation, and scrub drag handling when scrubbing is
    /// active.
    pub fn bind_scrub(&self, e: El) -> El {
        if !self.scrub_active() {
            return e;
        }
        let Some(lens) = &self.lens else {
            return e;
        };
        let cbs = self.callbacks(lens);
        let rate = self.scrub_rate;
        let base = e
            .focusable(false)
            .preserve_focus_on_press(true)
            .cursor(Cursor::ResizeEw)
            .touch_drag_axis(true);
        if let Some(codec) = &self.codec {
            let (lens, codec, ctrl, spec) =
                (lens.clone(), Rc::clone(codec), self.controlled.clone(), self.spec);
            return base.on_drag_handler(DragHandler::from_erased(move |mut s, d, tx| {
                let event = drag_to_scrub_event(d, tx);
                let effects = {
                    let Some(nf) = lens.try_call(s.reborrow()) else {
                        return;
                    };
                    if matches!(d.phase, Phase::Down)
                        && let Some(c) = &ctrl
                    {
                        controlled::sync_if_idle(nf, c, spec, None, Some(codec.as_ref()));
                    }
                    let ctx = CodecScrubContext {
                        codec: codec.as_ref(),
                        rate,
                        committed_text: nf.committed_text.as_deref(),
                        current_value: nf.value,
                        current_text: &nf.edit.text,
                    };
                    scrub::step_codec(&mut nf.codec_scrub, event, ctx)
                };
                apply_codec_scrub_effects(s, tx, &lens, codec.as_ref(), &cbs, effects);
            }));
        }
        let (lens, spec, group, ctrl) =
            (lens.clone(), self.spec, self.grouping_separator, self.controlled.clone());
        base.on_drag_handler(DragHandler::from_erased(move |mut s, d, tx| {
            let event = drag_to_scrub_event(d, tx);
            let effects = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                if matches!(d.phase, Phase::Down) {
                    if let Some(c) = &ctrl {
                        controlled::sync_if_idle(nf, c, spec, group, None);
                    } else {
                        spec.sync_pristine_with_grouping(nf, group);
                    }
                }
                let ctx = ScrubContext {
                    spec,
                    rate,
                    current_value: nf.value,
                    current_text: &nf.edit.text,
                };
                scrub::step_with_grouping(&mut nf.scrub, event, ctx, group)
            };
            apply_scrub_effects(s, tx, &lens, spec, group, &cbs, effects);
        }))
    }

    /// Attaches passive pointer-move observation to `e` so lost scrub releases finalize cleanly
    /// via [`crate::grip::Grip`].
    pub fn bind_scrub_observer(&self, e: El) -> El {
        if !self.scrub_active() {
            return e;
        }
        let Some(lens) = &self.lens else {
            return e;
        };
        let cbs = self.callbacks(lens);
        let rate = self.scrub_rate;
        if let Some(codec) = &self.codec {
            let (lens, codec) = (lens.clone(), Rc::clone(codec));
            return e.on_pointer_move_local_handler(PointerHandler::from_erased(
                move |mut s, p, tx| {
                    let effects = {
                        let Some(nf) = lens.try_call(s.reborrow()) else {
                            return;
                        };
                        let ctx = CodecScrubContext {
                            codec: codec.as_ref(),
                            rate,
                            committed_text: nf.committed_text.as_deref(),
                            current_value: nf.value,
                            current_text: &nf.edit.text,
                        };
                        scrub::step_codec(
                            &mut nf.codec_scrub,
                            ScrubEvent::PointerMoved { point: [p.window_x, p.window_y] },
                            ctx,
                        )
                    };
                    apply_codec_scrub_effects(s, tx, &lens, codec.as_ref(), &cbs, effects);
                },
            ));
        }
        let (lens, spec, group) = (lens.clone(), self.spec, self.grouping_separator);
        e.on_pointer_move_local_handler(PointerHandler::from_erased(move |mut s, p, tx| {
            let effects = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                let ctx = ScrubContext {
                    spec,
                    rate,
                    current_value: nf.value,
                    current_text: &nf.edit.text,
                };
                scrub::step_with_grouping(
                    &mut nf.scrub,
                    ScrubEvent::PointerMoved { point: [p.window_x, p.window_y] },
                    ctx,
                    group,
                )
            };
            apply_scrub_effects(s, tx, &lens, spec, group, &cbs, effects);
        }))
    }
}

fn drag_to_scrub_event(d: &rune::Drag, tx: &Tx) -> ScrubEvent {
    let point = d.window_point();
    let mods = tx.mods();
    match d.phase {
        Phase::Down => ScrubEvent::Down { point },
        Phase::Move => ScrubEvent::Move { point, shift: mods.shift, alt: mods.alt },
        Phase::Up => ScrubEvent::Up { point, cancelled: d.cancelled(), escaped: d.escaped() },
    }
}

fn bind_f64_input(
    mut e: El,
    lens: &NumberFieldLens,
    synced: &NumberFieldLens,
    spec: NumberFieldSpec,
    group: Option<char>,
    cbs: &Callbacks,
) -> El {
    {
        let (lens, cbs) = (synced.clone(), cbs.clone());
        e = e.on_input_change_handler(TxHandler::from_erased(move |mut s, tx| {
            let changed = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                spec.apply_input_change_with_grouping(nf, group)
                    .map(|next| (next, nf.committed_text.clone()))
            };
            if let Some((next, text)) = changed {
                cbs.emit_change(s, next, text.as_deref(), tx);
            }
        }));
    }
    for (force, is_submit) in [(true, true), (false, false)] {
        let (lens, cbs) = (lens.clone(), cbs.clone());
        let h = TxHandler::from_erased(move |mut s, tx| {
            let (out, text) = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                let out = spec.commit_with_grouping(nf, force, group);
                (out, nf.committed_text.clone())
            };
            if let Some(v) = out.changed
                && !cbs.emit_change(s.reborrow(), v, text.as_deref(), tx)
            {
                return;
            }
            if let Some(v) = out.committed {
                cbs.emit_commit(s, v, text.as_deref(), tx);
            }
        });
        e = if is_submit { e.on_submit_handler(h) } else { e.on_focus_lost_handler(h) };
    }
    {
        let (lens, cbs) = (synced.clone(), cbs.clone());
        e = e.on_step_handler(StepHandler::from_erased(move |mut s, delta, tx| {
            let (changed, committed, text) = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                let (ch, com) = spec.step_by_with_grouping(nf, delta, group);
                (ch, com, nf.committed_text.clone())
            };
            if let Some(v) = changed
                && !cbs.emit_change(s.reborrow(), v, text.as_deref(), tx)
            {
                return;
            }
            cbs.emit_commit(s, committed, text.as_deref(), tx);
        }));
    }
    {
        let (lens, cbs) = (synced.clone(), cbs.clone());
        e = e.on_set_value_handler(ValueHandler::from_erased(move |mut s, target, tx| {
            let applied = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                spec.set_numeric_with_grouping(nf, target, group)
                    .map(|(ch, com)| (ch, com, nf.committed_text.clone()))
            };
            if let Some((changed, committed, text)) = applied {
                if let Some(v) = changed
                    && !cbs.emit_change(s.reborrow(), v, text.as_deref(), tx)
                {
                    return;
                }
                cbs.emit_commit(s, committed, text.as_deref(), tx);
            }
        }));
    }
    e
}

fn bind_codec_input(
    mut e: El,
    lens: &NumberFieldLens,
    synced: &NumberFieldLens,
    codec: &Rc<dyn NumberFieldCodec>,
    cbs: &Callbacks,
) -> El {
    // Plain Escape reverts any uncommitted/invalid draft directly to the authoritative
    // committed canonical text before the runtime blurs the editor (so blur doesn't clamp or
    // commit the cancelled draft).
    {
        let lens = lens.clone();
        e = e.chain_on_input_key_handler(KeyHandler::from_erased(move |s, ev, _| {
            if ev.key == Key::Escape && ev.mods == Mods::default() {
                let Some(nf) = lens.try_call(s) else {
                    return false;
                };
                codec::cancel_codec_draft(nf);
            }
            false
        }));
    }
    {
        let (lens, codec, cbs) = (synced.clone(), Rc::clone(codec), cbs.clone());
        e = e.on_input_change_handler(TxHandler::from_erased(move |mut s, tx| {
            let changed = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                codec::apply_codec_input_change(codec.as_ref(), nf)
            };
            if let Some((next_text, approx)) = changed {
                cbs.emit_change(s, approx, next_text.as_deref(), tx);
            }
        }));
    }
    for (force, is_submit) in [(true, true), (false, false)] {
        let (lens, codec, cbs) = (lens.clone(), Rc::clone(codec), cbs.clone());
        let h = TxHandler::from_erased(move |mut s, tx| {
            let out = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                codec::commit_codec(codec.as_ref(), nf, force)
            };
            if let Some(t) = out.changed_text
                && !cbs.emit_change(s.reborrow(), out.approx_value, t.as_deref(), tx)
            {
                return;
            }
            if let Some(t) = out.committed_text {
                cbs.emit_commit(s, out.approx_value, t.as_deref(), tx);
            }
        });
        e = if is_submit { e.on_submit_handler(h) } else { e.on_focus_lost_handler(h) };
    }
    {
        let (lens, codec, cbs) = (synced.clone(), Rc::clone(codec), cbs.clone());
        e = e.on_step_handler(StepHandler::from_erased(move |mut s, delta, tx| {
            let (changed, committed, approx) = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                codec::step_codec_by(codec.as_ref(), nf, delta)
            };
            if let Some(t) = changed
                && !cbs.emit_change(s.reborrow(), approx, t.as_deref(), tx)
            {
                return;
            }
            cbs.emit_commit(s, approx, committed.as_deref(), tx);
        }));
    }
    {
        let (lens, codec, cbs) = (synced.clone(), Rc::clone(codec), cbs.clone());
        e = e.on_set_value_handler(ValueHandler::from_erased(move |mut s, target, tx| {
            let applied = {
                let Some(nf) = lens.try_call(s.reborrow()) else {
                    return;
                };
                codec::set_codec_numeric(codec.as_ref(), nf, target)
            };
            if let Some((changed, committed, approx)) = applied {
                if let Some(t) = changed
                    && !cbs.emit_change(s.reborrow(), approx, t.as_deref(), tx)
                {
                    return;
                }
                cbs.emit_commit(s, approx, committed.as_deref(), tx);
            }
        }));
    }
    e
}

fn focus_input_end(nf: &mut NumberFieldState) {
    if !nf.edit.focused {
        nf.edit.focused = true;
        let end = nf.edit.text.len();
        nf.edit.set_caret(end);
    }
}

fn apply_scrub_effects(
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

fn apply_codec_scrub_effects(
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
