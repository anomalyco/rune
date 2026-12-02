//! Event wiring for [`super::NumberField`]: binds interactive input, stepper, and scrub handlers
//! to the type-erased application state.

use std::rc::Rc;

use rune::{Drag, El, Phase, PointerEvent, Tx};

use super::bind::{Bind, Erased, LensFn, ScrubFn, ValueFn};
use super::scrub::{self, ScrubContext, ScrubEffect, ScrubEvent, ScrubPhase};
use super::spec::Spec;

pub(super) struct Wiring {
    pub(super) bind: Rc<dyn Bind>,
    pub(super) lens: LensFn,
    pub(super) on_change: Option<ValueFn>,
    pub(super) on_commit: Option<ValueFn>,
    pub(super) on_scrub: Option<ScrubFn>,
    pub(super) spec: Spec,
}

impl Wiring {
    pub(super) fn bind_interactive(&self, mut e: El) -> El {
        let (lens, on_change, spec) = (Rc::clone(&self.lens), self.on_change.clone(), self.spec);
        e = self.bind.input_change(
            e,
            Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                if let Some(next) = spec.apply_input_change(lens(s))
                    && let Some(cb) = &on_change
                {
                    cb(s, next, tx);
                }
            }),
        );

        let (lens, on_change, on_commit, spec) =
            (Rc::clone(&self.lens), self.on_change.clone(), self.on_commit.clone(), self.spec);
        e = self.bind.submit(
            e,
            Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                let out = spec.commit(lens(s), true);
                if let Some(v) = out.changed
                    && let Some(cb) = &on_change
                {
                    cb(s, v, tx);
                }
                if let Some(v) = out.committed
                    && let Some(cb) = &on_commit
                {
                    cb(s, v, tx);
                }
            }),
        );

        let (lens, on_change, on_commit, spec) =
            (Rc::clone(&self.lens), self.on_change.clone(), self.on_commit.clone(), self.spec);
        e = self.bind.focus_lost(
            e,
            Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                let out = spec.commit(lens(s), false);
                if let Some(v) = out.changed
                    && let Some(cb) = &on_change
                {
                    cb(s, v, tx);
                }
                if let Some(v) = out.committed
                    && let Some(cb) = &on_commit
                {
                    cb(s, v, tx);
                }
            }),
        );

        let (lens, on_change, on_commit, spec) =
            (Rc::clone(&self.lens), self.on_change.clone(), self.on_commit.clone(), self.spec);
        e = self.bind.step(
            e,
            Rc::new(move |s: &mut Erased, delta: i32, tx: &mut Tx| {
                let (changed, committed) = spec.step_by(lens(s), delta);
                if let Some(v) = changed
                    && let Some(cb) = &on_change
                {
                    cb(s, v, tx);
                }
                if let Some(cb) = &on_commit {
                    cb(s, committed, tx);
                }
            }),
        );

        let (lens, on_change, on_commit, spec) =
            (Rc::clone(&self.lens), self.on_change.clone(), self.on_commit.clone(), self.spec);
        self.bind.set_value(
            e,
            Rc::new(move |s: &mut Erased, target: f64, tx: &mut Tx| {
                if let Some((changed, committed)) = spec.set_numeric(lens(s), target) {
                    if let Some(v) = changed
                        && let Some(cb) = &on_change
                    {
                        cb(s, v, tx);
                    }
                    if let Some(cb) = &on_commit {
                        cb(s, committed, tx);
                    }
                }
            }),
        )
    }

    pub(super) fn bind_step_press(&self, e: El, delta: i32) -> El {
        let (lens, on_change, on_commit, spec) =
            (Rc::clone(&self.lens), self.on_change.clone(), self.on_commit.clone(), self.spec);
        self.bind.press(
            e,
            Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                let (changed, committed) = spec.step_by(lens(s), delta);
                if let Some(v) = changed
                    && let Some(cb) = &on_change
                {
                    cb(s, v, tx);
                }
                if let Some(cb) = &on_commit {
                    cb(s, committed, tx);
                }
            }),
        )
    }

    pub(super) fn bind_scrub(&self, e: El, rate: f32) -> El {
        let (lens, on_change, on_commit, on_scrub, spec) = (
            Rc::clone(&self.lens),
            self.on_change.clone(),
            self.on_commit.clone(),
            self.on_scrub.clone(),
            self.spec,
        );
        self.bind.drag(
            e,
            Rc::new(move |s: &mut Erased, d: &mut Drag, tx: &mut Tx| {
                let point = d.window_point();
                let mods = tx.mods();
                let event = match d.phase {
                    Phase::Down => ScrubEvent::Down { point },
                    Phase::Move => ScrubEvent::Move { point, shift: mods.shift, alt: mods.alt },
                    Phase::Up => ScrubEvent::Up { point, cancelled: d.cancelled(), escaped: d.escaped() },
                };
                let effects = {
                    let nf = lens(s);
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
            }),
        )
    }

    pub(super) fn bind_scrub_pointer_move(&self, e: El, rate: f32) -> El {
        let (lens, on_change, on_commit, on_scrub, spec) = (
            Rc::clone(&self.lens),
            self.on_change.clone(),
            self.on_commit.clone(),
            self.on_scrub.clone(),
            self.spec,
        );
        self.bind.pointer_move(
            e,
            Rc::new(move |s: &mut Erased, p: PointerEvent, tx: &mut Tx| {
                let effects = {
                    let nf = lens(s);
                    let ctx = ScrubContext {
                        spec,
                        rate,
                        current_value: nf.value,
                        current_text: &nf.edit.text,
                    };
                    scrub::step(&mut nf.scrub, ScrubEvent::PointerMoved { point: [p.window_x, p.window_y] }, ctx)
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
            }),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_scrub_effects(
    s: &mut Erased,
    tx: &mut Tx,
    lens: &LensFn,
    spec: Spec,
    on_change: Option<&ValueFn>,
    on_commit: Option<&ValueFn>,
    on_scrub: Option<&ScrubFn>,
    effects: rune::machine::Effects<ScrubEffect>,
) {
    if effects.is_empty() {
        tx.live_only();
        return;
    }
    for effect in effects {
        match effect {
            ScrubEffect::Began(start) => {
                if let Some(cb) = on_scrub {
                    cb(s, start, ScrubPhase::Began, tx);
                }
            }
            ScrubEffect::Changed(value) => {
                spec.apply_scrub(lens(s), value);
                if let Some(cb) = on_scrub {
                    cb(s, value, ScrubPhase::Changed, tx);
                } else if let Some(cb) = on_change {
                    cb(s, Some(value), tx);
                }
            }
            ScrubEffect::Ended(value) => {
                if let Some(cb) = on_scrub {
                    cb(s, value, ScrubPhase::Ended, tx);
                } else if let Some(cb) = on_commit {
                    let committed = lens(s).value;
                    cb(s, committed, tx);
                }
            }
            ScrubEffect::Cancelled { start_numeric, restore_value, restore_text, changed } => {
                spec.restore_scrub(lens(s), restore_value, restore_text);
                if let Some(cb) = on_scrub {
                    cb(s, start_numeric, ScrubPhase::Cancelled, tx);
                } else if changed
                    && let Some(cb) = on_change
                {
                    cb(s, restore_value, tx);
                }
            }
            ScrubEffect::FocusInput => {
                let nf = lens(s);
                if !nf.edit.focused {
                    nf.edit.focused = true;
                    let end = nf.edit.text.len();
                    nf.edit.set_caret(end);
                }
            }
        }
    }
}