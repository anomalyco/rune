//! Type-erased lens and callback handles for [`super::NumberField`], built on `rune`'s
//! single-`Rc` [`StateAccess`] / [`EditLens`] handle convention.

use std::rc::Rc;

use rune::{EditLens, StateAccess, TextEdit, Tx};

use super::NumberFieldState;
use super::scrub::ScrubPhase;

fn lens_access_opt<
    F: for<'a> Fn(StateAccess<'a>) -> Option<&'a mut NumberFieldState> + 'static,
>(
    f: F,
) -> F {
    f
}

fn edit_access_opt<F: for<'a> Fn(StateAccess<'a>) -> Option<&'a mut TextEdit> + 'static>(
    f: F,
) -> F {
    f
}

/// Type-erased mutable projection from application state to [`NumberFieldState`].
///
/// Lenses built with [`Self::new_opt`] or [`Self::from_erased_opt`] may return `None` when the
/// target [`NumberFieldState`] has gone away (for example a closed dialog or removed row); wired
/// handlers then drop the event without mutating state.
#[derive(Clone)]
pub struct NumberFieldLens {
    access: Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut NumberFieldState>>,
    fallible: bool,
}

impl NumberFieldLens {
    /// Creates a lens projecting `&mut S` to `&mut NumberFieldState`.
    pub fn new<S: 'static>(
        f: impl for<'a> Fn(&'a mut S) -> &'a mut NumberFieldState + 'static,
    ) -> Self {
        Self {
            access: Rc::new(lens_access_opt(move |s| Some(f(s.downcast::<S>())))),
            fallible: false,
        }
    }

    /// Creates a fallible lens projecting `&mut S` to `Option<&mut NumberFieldState>`.
    ///
    /// Returning `None` declines the event or focus sync when the target [`NumberFieldState`] no
    /// longer exists in `S`, as if the field were disabled.
    pub fn new_opt<S: 'static>(
        f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut NumberFieldState> + 'static,
    ) -> Self {
        Self {
            access: Rc::new(lens_access_opt(move |s| f(s.downcast::<S>()))),
            fallible: true,
        }
    }

    /// Creates a lens directly over [`StateAccess`].
    pub fn from_erased(
        f: impl for<'a> Fn(StateAccess<'a>) -> &'a mut NumberFieldState + 'static,
    ) -> Self {
        Self { access: Rc::new(lens_access_opt(move |s| Some(f(s)))), fallible: false }
    }

    /// Creates a fallible lens directly over [`StateAccess`].
    pub fn from_erased_opt(
        f: impl for<'a> Fn(StateAccess<'a>) -> Option<&'a mut NumberFieldState> + 'static,
    ) -> Self {
        Self { access: Rc::new(lens_access_opt(f)), fallible: true }
    }

    pub(super) fn is_fallible(&self) -> bool {
        self.fallible
    }

    pub(super) fn with_fallible(mut self, fallible: bool) -> Self {
        self.fallible = fallible;
        self
    }

    pub(super) fn try_call<'a>(&self, state: StateAccess<'a>) -> Option<&'a mut NumberFieldState> {
        (self.access)(state)
    }

    pub(super) fn to_edit_lens(&self) -> EditLens {
        let access = Rc::clone(&self.access);
        EditLens::from_erased_opt(edit_access_opt(move |s| access(s).map(|nf| &mut nf.edit)))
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

/// Type-erased `on_change_text` / `on_commit_text` callback handle carrying the authoritative
/// committed canonical text (`None` when empty, distinct from `Some("0")`).
#[derive(Clone)]
pub struct NumberFieldTextHandler {
    access: Rc<dyn Fn(StateAccess<'_>, Option<&str>, &mut Tx)>,
}

impl NumberFieldTextHandler {
    /// Wraps a typed canonical-text callback `(&mut S, Option<&str>, &mut Tx)`.
    pub fn new<S: 'static>(f: impl Fn(&mut S, Option<&str>, &mut Tx) + 'static) -> Self {
        Self { access: Rc::new(move |s, t, tx| f(s.downcast::<S>(), t, tx)) }
    }

    /// Creates a handler directly over [`StateAccess`].
    pub fn from_erased(f: impl Fn(StateAccess<'_>, Option<&str>, &mut Tx) + 'static) -> Self {
        Self { access: Rc::new(f) }
    }

    fn call(&self, state: StateAccess<'_>, text: Option<&str>, tx: &mut Tx) {
        (self.access)(state, text, tx);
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

/// Type-erased `on_scrub_text` callback handle carrying the authoritative canonical text and
/// [`ScrubPhase`] (`None` when scrubbing starts on or cancels back to an empty field).
#[derive(Clone)]
pub struct NumberFieldScrubTextHandler {
    access: Rc<dyn Fn(StateAccess<'_>, Option<&str>, ScrubPhase, &mut Tx)>,
}

impl NumberFieldScrubTextHandler {
    /// Wraps a typed scrub canonical-text lifecycle callback.
    pub fn new<S: 'static>(
        f: impl Fn(&mut S, Option<&str>, ScrubPhase, &mut Tx) + 'static,
    ) -> Self {
        Self { access: Rc::new(move |s, t, phase, tx| f(s.downcast::<S>(), t, phase, tx)) }
    }

    /// Creates a handler directly over [`StateAccess`].
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, Option<&str>, ScrubPhase, &mut Tx) + 'static,
    ) -> Self {
        Self { access: Rc::new(f) }
    }

    fn call(&self, state: StateAccess<'_>, text: Option<&str>, phase: ScrubPhase, tx: &mut Tx) {
        (self.access)(state, text, phase, tx);
    }
}

#[derive(Clone)]
pub(super) struct Callbacks {
    pub(super) lens: NumberFieldLens,
    pub(super) on_change: Option<NumberFieldValueHandler>,
    pub(super) on_change_text: Option<NumberFieldTextHandler>,
    pub(super) on_commit: Option<NumberFieldValueHandler>,
    pub(super) on_commit_text: Option<NumberFieldTextHandler>,
    pub(super) on_scrub: Option<NumberFieldScrubHandler>,
    pub(super) on_scrub_text: Option<NumberFieldScrubTextHandler>,
}

impl Callbacks {
    fn target_alive(&self, state: StateAccess<'_>) -> bool {
        !self.lens.is_fallible() || self.lens.try_call(state).is_some()
    }

    /// Emits `on_change` and (if a fallible target still exists) `on_change_text`. Returns `false`
    /// when a change callback dismissed a fallible target so a trailing commit should be skipped.
    pub(super) fn emit_change(
        &self,
        mut state: StateAccess<'_>,
        value: Option<f64>,
        text: Option<&str>,
        tx: &mut Tx,
    ) -> bool {
        let mut ran = false;
        if let Some(cb) = &self.on_change {
            cb.call(state.reborrow(), value, tx);
            ran = true;
        }
        if let Some(cb) = &self.on_change_text {
            if ran && !self.target_alive(state.reborrow()) {
                return false;
            }
            cb.call(state.reborrow(), text, tx);
            ran = true;
        }
        !ran || self.target_alive(state)
    }

    pub(super) fn emit_commit(
        &self,
        mut state: StateAccess<'_>,
        value: Option<f64>,
        text: Option<&str>,
        tx: &mut Tx,
    ) {
        let mut ran = false;
        if let Some(cb) = &self.on_commit {
            cb.call(state.reborrow(), value, tx);
            ran = true;
        }
        if let Some(cb) = &self.on_commit_text
            && (!ran || self.target_alive(state.reborrow()))
        {
            cb.call(state, text, tx);
        }
    }

    pub(super) fn has_scrub(&self) -> bool {
        self.on_scrub.is_some() || self.on_scrub_text.is_some()
    }

    pub(super) fn emit_scrub(
        &self,
        mut state: StateAccess<'_>,
        value: Option<f64>,
        text: Option<&str>,
        phase: ScrubPhase,
        tx: &mut Tx,
    ) {
        let mut ran = false;
        if let (Some(cb), Some(v)) = (&self.on_scrub, value) {
            cb.call(state.reborrow(), v, phase, tx);
            ran = true;
        }
        if let Some(cb) = &self.on_scrub_text
            && (!ran || self.target_alive(state.reborrow()))
        {
            cb.call(state, text, phase, tx);
        }
    }
}
