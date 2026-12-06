//! Type-erased handler handles and slot-binding helper ([`NumberFieldWiring`]) for
//! [`super::NumberField`], built on `rune`'s single-`Rc` handler handles (`EditLens`, `TxHandler`,
//! `BoolHandler`, `KeyHandler`, `DragHandler`, `PointerHandler`, `StepHandler`, `ValueHandler`,
//! `StateAccess`).

use std::rc::Rc;

use rune::machine::Effects;
use rune::{
    BoolHandler, Cursor, DragHandler, EditLens, El, KeyHandler, Phase, PointerHandler, StateAccess,
    StepHandler, TextEdit, Tx, TxHandler, ValueHandler,
};

use super::NumberFieldState;
use super::scrub::{self, ScrubContext, ScrubEffect, ScrubEvent, ScrubPhase};
use super::spec::NumberFieldSpec;

fn lens_access<F: for<'a> Fn(StateAccess<'a>) -> &'a mut NumberFieldState + 'static>(f: F) -> F {
    f
}

fn edit_access<F: for<'a> Fn(StateAccess<'a>) -> &'a mut TextEdit + 'static>(f: F) -> F {
    f
}

/// Type-erased mutable projection from application state to [`NumberFieldState`].
#[derive(Clone)]
pub struct NumberFieldLens {
    access: Rc<dyn for<'a> Fn(StateAccess<'a>) -> &'a mut NumberFieldState>,
}

impl NumberFieldLens {
    /// Creates a lens projecting `&mut S` to `&mut NumberFieldState`.
    pub fn new<S: 'static>(
        f: impl for<'a> Fn(&'a mut S) -> &'a mut NumberFieldState + 'static,
    ) -> Self {
        Self { access: Rc::new(lens_access(move |s| f(s.downcast::<S>()))) }
    }

    /// Creates a lens directly over [`StateAccess`].
    pub fn from_erased(
        f: impl for<'a> Fn(StateAccess<'a>) -> &'a mut NumberFieldState + 'static,
    ) -> Self {
        Self { access: Rc::new(lens_access(f)) }
    }

    fn call<'a>(&self, state: StateAccess<'a>) -> &'a mut NumberFieldState {
        (self.access)(state)
    }

    fn to_edit_lens(&self) -> EditLens {
        let access = Rc::clone(&self.access);
        EditLens::from_erased(edit_access(move |s| &mut access(s).edit))
    }
}

/// Type-erased `on_change` / `on_commit` callback handle for [`super::NumberField`].
#[derive(Clone)]
pub struct NumberFieldValueHandler {
    access: Rc<dyn Fn(StateAccess<'_>, Option<f64>, &mut Tx)>,
}

impl NumberFieldValueHandler {
    /// Wraps a typed value callback `(&mut S, Option<f64>, &mut Tx)`.
    pub fn new<S: 'static>(f: impl Fn(&mut S, Option<f64>, &mut Tx) + 'static) -> Self {
        Self { access: Rc::new(move |s, v, tx| f(s.downcast::<S>(), v, tx)) }
    }

    /// Creates a handler directly over [`StateAccess`].
    pub fn from_erased(f: impl Fn(StateAccess<'_>, Option<f64>, &mut Tx) + 'static) -> Self {
        Self { access: Rc::new(f) }
    }

    fn call(&self, state: StateAccess<'_>, value: Option<f64>, tx: &mut Tx) {
        (self.access)(state, value, tx);
    }
}

/// Type-erased `on_scrub` callback handle for [`super::NumberField`].
#[derive(Clone)]
pub struct NumberFieldScrubHandler {
    access: Rc<dyn Fn(StateAccess<'_>, f64, ScrubPhase, &mut Tx)>,
}

impl NumberFieldScrubHandler {
    /// Wraps a typed scrub lifecycle callback `(&mut S, f64, ScrubPhase, &mut Tx)`.
    pub fn new<S: 'static>(f: impl Fn(&mut S, f64, ScrubPhase, &mut Tx) + 'static) -> Self {
        Self { access: Rc::new(move |s, v, phase, tx| f(s.downcast::<S>(), v, phase, tx)) }
    }

    /// Creates a handler directly over [`StateAccess`].
    pub fn from_erased(f: impl Fn(StateAccess<'_>, f64, ScrubPhase, &mut Tx) + 'static) -> Self {
        Self { access: Rc::new(f) }
    }

    fn call(&self, state: StateAccess<'_>, value: f64, phase: ScrubPhase, tx: &mut Tx) {
        (self.access)(state, value, phase, tx);
    }
}

/// Resolved headless wiring for attaching `role="spinbutton"` semantics, stepping, commit, and
/// pointer-scrub handlers onto caller-arranged [`El`] slots.
pub struct NumberFieldWiring {
    pub(super) spec: NumberFieldSpec,
    pub(super) value: Option<f64>,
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
    pub(super) on_commit: Option<NumberFieldValueHandler>,
    pub(super) on_scrub: Option<NumberFieldScrubHandler>,
    pub(super) on_focus_change: Option<BoolHandler>,
    pub(super) on_key: Option<KeyHandler>,
}

impl NumberFieldWiring {
    /// Returns the normalized [`NumberFieldSpec`].
    pub fn spec(&self) -> NumberFieldSpec {
        self.spec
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
        if let (Some(v), Some((min, max))) = (self.value, self.spec.finite_bounds()) {
            e = e.range_value(v, min, max).range_step(self.spec.step);
        }
        if self.disabled {
            return e;
        }
        if let Some(f) = &self.on_focus_change {
            e = e.on_focus_change_handler(f.clone());
        }
        if let Some(f) = &self.on_key {
            e = e.on_input_key_handler(f.clone());
        }
        let Some(lens) = &self.lens else {
            return e;
        };
        e = e.on_edit_handler(lens.to_edit_lens());
        if self.read_only {
            return e;
        }
        let spec = self.spec;
        {
            let (lens, on_change) = (lens.clone(), self.on_change.clone());
            e = e.on_input_change_handler(TxHandler::from_erased(move |mut s, tx| {
                if let Some(next) = spec.apply_input_change(lens.call(s.reborrow()))
                    && let Some(cb) = &on_change
                {
                    cb.call(s, next, tx);
                }
            }));
        }
        for (force, is_submit) in [(true, true), (false, false)] {
            let (lens, on_change, on_commit) =
                (lens.clone(), self.on_change.clone(), self.on_commit.clone());
            let h = TxHandler::from_erased(move |mut s, tx| {
                let out = spec.commit(lens.call(s.reborrow()), force);
                if let Some(v) = out.changed
                    && let Some(cb) = &on_change
                {
                    cb.call(s.reborrow(), v, tx);
                }
                if let Some(v) = out.committed
                    && let Some(cb) = &on_commit
                {
                    cb.call(s, v, tx);
                }
            });
            e = if is_submit { e.on_submit_handler(h) } else { e.on_focus_lost_handler(h) };
        }
        {
            let (lens, on_change, on_commit) =
                (lens.clone(), self.on_change.clone(), self.on_commit.clone());
            e = e.on_step_handler(StepHandler::from_erased(move |mut s, delta, tx| {
                let (changed, committed) = spec.step_by(lens.call(s.reborrow()), delta);
                if let Some(v) = changed
                    && let Some(cb) = &on_change
                {
                    cb.call(s.reborrow(), v, tx);
                }
                if let Some(cb) = &on_commit {
                    cb.call(s, committed, tx);
                }
            }));
        }
        {
            let (lens, on_change, on_commit) =
                (lens.clone(), self.on_change.clone(), self.on_commit.clone());
            e = e.on_set_value_handler(ValueHandler::from_erased(move |mut s, target, tx| {
                if let Some((changed, committed)) = spec.set_numeric(lens.call(s.reborrow()), target)
                {
                    if let Some(v) = changed
                        && let Some(cb) = &on_change
                    {
                        cb.call(s.reborrow(), v, tx);
                    }
                    if let Some(cb) = &on_commit {
                        cb.call(s, committed, tx);
                    }
                }
            }));
        }
        e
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
        if let Some(lens) = &self.lens {
            let (lens, on_change, on_commit, spec) =
                (lens.clone(), self.on_change.clone(), self.on_commit.clone(), self.spec);
            e = e.on_press_handler(TxHandler::from_erased(move |mut s, tx| {
                let (changed, committed) = spec.step_by(lens.call(s.reborrow()), delta);
                if let Some(v) = changed
                    && let Some(cb) = &on_change
                {
                    cb.call(s.reborrow(), v, tx);
                }
                if let Some(cb) = &on_commit {
                    cb.call(s, committed, tx);
                }
            }));
        }
        e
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
        let (lens, on_change, on_commit, on_scrub, spec, rate) = (
            lens.clone(),
            self.on_change.clone(),
            self.on_commit.clone(),
            self.on_scrub.clone(),
            self.spec,
            self.scrub_rate,
        );
        e.focusable(false)
            .preserve_focus_on_press(true)
            .cursor(Cursor::ResizeEw)
            .touch_drag_axis(true)
            .on_drag_handler(DragHandler::from_erased(move |mut s, d, tx| {
                let point = d.window_point();
                let mods = tx.mods();
                let event = match d.phase {
                    Phase::Down => ScrubEvent::Down { point },
                    Phase::Move => ScrubEvent::Move { point, shift: mods.shift, alt: mods.alt },
                    Phase::Up => {
                        ScrubEvent::Up { point, cancelled: d.cancelled(), escaped: d.escaped() }
                    }
                };
                let effects = {
                    let nf = lens.call(s.reborrow());
                    let ctx = ScrubContext {
                        spec,
                        rate,
                        current_value: nf.value,
                        current_text: &nf.edit.text,
                    };
                    scrub::step(&mut nf.scrub, event, ctx)
                };
                apply_scrub_effects(
                    s,
                    tx,
                    &lens,
                    spec,
                    on_change.as_ref(),
                    on_commit.as_ref(),
                    on_scrub.as_ref(),
                    effects,
                );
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
        let (lens, on_change, on_commit, on_scrub, spec, rate) = (
            lens.clone(),
            self.on_change.clone(),
            self.on_commit.clone(),
            self.on_scrub.clone(),
            self.spec,
            self.scrub_rate,
        );
        e.on_pointer_move_local_handler(PointerHandler::from_erased(move |mut s, p, tx| {
            let effects = {
                let nf = lens.call(s.reborrow());
                let ctx = ScrubContext {
                    spec,
                    rate,
                    current_value: nf.value,
                    current_text: &nf.edit.text,
                };
                scrub::step(
                    &mut nf.scrub,
                    ScrubEvent::PointerMoved { point: [p.window_x, p.window_y] },
                    ctx,
                )
            };
            apply_scrub_effects(
                s,
                tx,
                &lens,
                spec,
                on_change.as_ref(),
                on_commit.as_ref(),
                on_scrub.as_ref(),
                effects,
            );
        }))
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_scrub_effects(
    mut state: StateAccess<'_>,
    tx: &mut Tx,
    lens: &NumberFieldLens,
    spec: NumberFieldSpec,
    on_change: Option<&NumberFieldValueHandler>,
    on_commit: Option<&NumberFieldValueHandler>,
    on_scrub: Option<&NumberFieldScrubHandler>,
    effects: Effects<ScrubEffect>,
) {
    if effects.is_empty() {
        tx.live_only();
        return;
    }
    for effect in effects {
        match effect {
            ScrubEffect::Began(start) => {
                if let Some(cb) = on_scrub {
                    cb.call(state.reborrow(), start, ScrubPhase::Began, tx);
                }
            }
            ScrubEffect::Changed(value) => {
                spec.apply_scrub(lens.call(state.reborrow()), value);
                if let Some(cb) = on_scrub {
                    cb.call(state.reborrow(), value, ScrubPhase::Changed, tx);
                } else if let Some(cb) = on_change {
                    cb.call(state.reborrow(), Some(value), tx);
                }
            }
            ScrubEffect::Ended(value) => {
                if let Some(cb) = on_scrub {
                    cb.call(state.reborrow(), value, ScrubPhase::Ended, tx);
                } else if let Some(cb) = on_commit {
                    let committed = lens.call(state.reborrow()).value;
                    cb.call(state.reborrow(), committed, tx);
                }
            }
            ScrubEffect::Cancelled { start_numeric, restore_value, restore_text, changed } => {
                spec.restore_scrub(lens.call(state.reborrow()), restore_value, restore_text);
                if let Some(cb) = on_scrub {
                    cb.call(state.reborrow(), start_numeric, ScrubPhase::Cancelled, tx);
                } else if changed
                    && let Some(cb) = on_change
                {
                    cb.call(state.reborrow(), restore_value, tx);
                }
            }
            ScrubEffect::FocusInput => {
                let nf = lens.call(state.reborrow());
                if !nf.edit.focused {
                    nf.edit.focused = true;
                    let end = nf.edit.text.len();
                    nf.edit.set_caret(end);
                }
            }
        }
    }
}
