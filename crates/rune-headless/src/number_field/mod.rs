//! Headless numeric spinbutton primitive ([`NumberField`]), state container
//! ([`NumberFieldState`]), parsing/formatting/stepping rules ([`NumberFieldSpec`]), draft state
//! machine ([`DraftState`]), and sideways pointer-scrub state machine ([`ScrubState`]).

mod draft;
mod scrub;
mod spec;
mod wiring;

use std::ops::RangeInclusive;

use rune::{BoolHandler, El, KeyEvent, KeyHandler, TextEdit, TextStyle, Tx, row, text_input};

pub use self::draft::{DraftEffect, DraftEvent, DraftState, step as step_draft};
pub use self::scrub::{
    DEFAULT_SCRUB_RATE, SCRUB_DEAD_ZONE, ScrubContext, ScrubEffect, ScrubEvent, ScrubPhase,
    ScrubState, normalize_scrub_rate, step as step_scrub,
};
pub use self::spec::{
    CommitOutcome, Draft, NumberFieldSpec, format_number, normalize_zero, parse_commit_number,
    parse_draft, round_to_decimals,
};
pub use self::wiring::{
    NumberFieldLens, NumberFieldScrubHandler, NumberFieldValueHandler, NumberFieldWiring,
};

/// State for an editable [`NumberField`]: owns the [`TextEdit`] buffer alongside the last
/// accepted typed numeric value (`Option<f64>`, where `None` is an empty optional field,
/// distinct from `Some(0.0)`).
#[derive(Clone, Debug, Default)]
pub struct NumberFieldState {
    pub(super) edit: TextEdit,
    pub(super) value: Option<f64>,
    pub(super) draft: DraftState,
    pub(super) scrub: ScrubState,
}

impl NumberFieldState {
    /// Creates state initialized to `value`. Non-finite values are treated as empty (`None`),
    /// and `-0.0` is normalized to `0.0`.
    pub fn new(value: Option<f64>) -> NumberFieldState {
        let value = value.filter(|v| v.is_finite()).map(normalize_zero);
        let text = value.map(|v| format_number(v, None, false)).unwrap_or_default();
        NumberFieldState {
            edit: TextEdit::new(&text),
            value,
            draft: DraftState::Synced,
            scrub: ScrubState::Idle,
        }
    }

    /// Creates an empty state (`value() == None`, distinct from `Some(0.0)`).
    pub fn empty() -> NumberFieldState {
        NumberFieldState::default()
    }

    /// The last accepted typed numeric value (`None` when empty, distinct from `Some(0.0)`).
    pub fn value(&self) -> Option<f64> {
        self.value
    }

    /// Convenience accessor for integer fields: rounds [`Self::value`] to `i64`.
    pub fn as_i64(&self) -> Option<i64> {
        self.value.map(|v| v.round() as i64)
    }

    /// The live text inside the editor, including editable intermediate text such as `-` or `1.`.
    pub fn text(&self) -> &str {
        &self.edit.text
    }

    /// The underlying [`TextEdit`] buffer.
    pub fn edit(&self) -> &TextEdit {
        &self.edit
    }

    /// Mutable access to the underlying [`TextEdit`] buffer (for focus, selection, or caret
    /// control).
    pub fn edit_mut(&mut self) -> &mut TextEdit {
        &mut self.edit
    }

    /// Whether the accepted value is empty (`None`), distinct from `Some(0.0)`.
    pub fn is_empty(&self) -> bool {
        self.value.is_none()
    }

    /// Whether the inner editor currently has keyboard focus.
    pub fn is_focused(&self) -> bool {
        self.edit.focused
    }

    /// Whether the current draft text is unparseable, exceeds configured decimal places, or lies
    /// outside configured bounds before commit.
    pub fn is_invalid(&self) -> bool {
        self.draft.is_invalid()
    }

    /// Programmatically sets the value and updates the editor text to match, clearing any draft
    /// validation error.
    pub fn set_value(&mut self, value: Option<f64>) {
        let value = value.filter(|v| v.is_finite()).map(normalize_zero);
        let text = value.map(|v| format_number(v, None, false)).unwrap_or_default();
        self.set_value_formatted(value, text);
    }

    /// Programmatically sets the value alongside explicit formatted display text.
    pub fn set_value_formatted(&mut self, value: Option<f64>, text: impl Into<String>) {
        self.value = value.filter(|v| v.is_finite()).map(normalize_zero);
        let text = text.into();
        if self.edit.text != text {
            self.edit.replace_text(text);
        }
        draft::step(&mut self.draft, DraftEvent::Settled);
    }
}

/// Composable headless numeric field (`role="spinbutton"`) with zero default visual chrome.
///
/// Call [`Self::wiring`] to decorate custom layouts with [`NumberFieldWiring`] (as styled
/// `rune_kit::NumberField` does), or attach optional [`Self::input`], [`Self::scrub_target`],
/// [`Self::decrement_button`], [`Self::increment_button`], and [`Self::container`] slots and call
/// [`Self::build`].
pub struct NumberField {
    state: NumberFieldState,
    min: Option<f64>,
    max: Option<f64>,
    step: f64,
    page_step: Option<f64>,
    decimals: Option<u8>,
    fixed_decimals: bool,
    allow_empty: bool,
    label: Option<String>,
    placeholder: Option<String>,
    description: Option<String>,
    invalid: bool,
    read_only: bool,
    disabled: bool,
    scrub: bool,
    scrub_rate: f32,
    input: Option<El>,
    scrub_target: Option<El>,
    decrement_button: Option<El>,
    increment_button: Option<El>,
    container: Option<El>,
    lens: Option<NumberFieldLens>,
    on_change: Option<NumberFieldValueHandler>,
    on_commit: Option<NumberFieldValueHandler>,
    on_scrub: Option<NumberFieldScrubHandler>,
    on_focus_change: Option<BoolHandler>,
    on_key: Option<KeyHandler>,
}

impl NumberField {
    /// Creates a headless number field snapshot from `state`.
    pub fn new(state: &NumberFieldState) -> NumberField {
        NumberField {
            state: state.clone(),
            min: None,
            max: None,
            step: 1.0,
            page_step: None,
            decimals: None,
            fixed_decimals: false,
            allow_empty: true,
            label: None,
            placeholder: None,
            description: None,
            invalid: false,
            read_only: false,
            disabled: false,
            scrub: false,
            scrub_rate: DEFAULT_SCRUB_RATE,
            input: None,
            scrub_target: None,
            decrement_button: None,
            increment_button: None,
            container: None,
            lens: None,
            on_change: None,
            on_commit: None,
            on_scrub: None,
            on_focus_change: None,
            on_key: None,
        }
    }

    /// Sets the inclusive minimum value.
    pub fn min(mut self, min: f64) -> Self {
        self.min = Some(min);
        self
    }

    /// Sets the inclusive maximum value.
    pub fn max(mut self, max: f64) -> Self {
        self.max = Some(max);
        self
    }

    /// Sets both inclusive minimum and maximum bounds.
    pub fn range(mut self, range: RangeInclusive<f64>) -> Self {
        self.min = Some(*range.start());
        self.max = Some(*range.end());
        self
    }

    /// Sets the single-step increment (default `1.0`).
    pub fn step(mut self, step: f64) -> Self {
        self.step = step;
        self
    }

    /// Sets the page-step increment (default `step * 10.0`).
    pub fn page_step(mut self, step: f64) -> Self {
        self.page_step = Some(step);
        self
    }

    /// Sets the maximum fractional decimal places (0 for integers).
    pub fn decimals(mut self, decimals: u8) -> Self {
        self.decimals = Some(decimals);
        self
    }

    /// Restricts the field to whole numbers (shorthand for `.decimals(0)`).
    pub fn integer(self) -> Self {
        self.decimals(0)
    }

    /// Pads trailing zeros when [`Self::decimals`] is set (default `false`).
    pub fn fixed_decimals(mut self, fixed: bool) -> Self {
        self.fixed_decimals = fixed;
        self
    }

    /// Whether clearing the field yields `None` (default `true`).
    pub fn allow_empty(mut self, allow: bool) -> Self {
        self.allow_empty = allow;
        self
    }

    /// Accessible label (`aria-label`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Fallback accessible name used when [`Self::label`] is absent or empty.
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    /// Accessible description (`aria-description`).
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Marks the field invalid (combined with [`NumberFieldState::is_invalid`] when enabled).
    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    /// Marks the field read-only (focusable/selectable, no editing/stepping/scrubbing handlers).
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Disables the field and drops all interactive handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Enables sideways pointer scrubbing (default `false`).
    pub fn scrub(mut self, enabled: bool) -> Self {
        self.scrub = enabled;
        self
    }

    /// Horizontal pointer travel in window points per `step` while scrubbing (default `4.0`).
    pub fn scrub_rate(mut self, points_per_step: f32) -> Self {
        self.scrub_rate = points_per_step;
        self
    }

    /// Supplies the custom inner `text_input` [`El`] used by [`Self::build`].
    pub fn input(mut self, input: El) -> Self {
        self.input = Some(input);
        self
    }

    /// Supplies an optional scrub-handle [`El`] wired by [`Self::build`].
    pub fn scrub_target(mut self, target: El) -> Self {
        self.scrub_target = Some(target);
        self
    }

    /// Supplies an optional decrement button [`El`] wired by [`Self::build`].
    pub fn decrement_button(mut self, button: El) -> Self {
        self.decrement_button = Some(button);
        self
    }

    /// Supplies an optional increment button [`El`] wired by [`Self::build`].
    pub fn increment_button(mut self, button: El) -> Self {
        self.increment_button = Some(button);
        self
    }

    /// Supplies a custom outer container [`El`] for [`Self::build`].
    pub fn container(mut self, container: El) -> Self {
        self.container = Some(container);
        self
    }

    /// Binds this field to its [`NumberFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut NumberFieldState + 'static,
    ) -> Self {
        self.lens = Some(NumberFieldLens::new(f));
        self
    }

    /// Installs a pre-erased [`NumberFieldLens`].
    pub fn on_edit_lens(mut self, lens: NumberFieldLens) -> Self {
        self.lens = Some(lens);
        self
    }

    /// Called whenever the accepted typed value changes.
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, Option<f64>) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<f64>, &mut Tx) + 'static,
    ) -> Self {
        self.on_change = Some(NumberFieldValueHandler::new(f));
        self
    }

    /// Installs a pre-erased [`NumberFieldValueHandler`] for `on_change`.
    pub fn on_change_handler(mut self, handler: NumberFieldValueHandler) -> Self {
        self.on_change = Some(handler);
        self
    }

    /// Called when the user commits a value via Enter, blur after editing, stepping, or assistive
    /// numeric `SetValue`.
    pub fn on_commit<S: 'static>(self, f: impl Fn(&mut S, Option<f64>) + 'static) -> Self {
        self.on_commit_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_commit`] with access to [`Tx`].
    pub fn on_commit_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<f64>, &mut Tx) + 'static,
    ) -> Self {
        self.on_commit = Some(NumberFieldValueHandler::new(f));
        self
    }

    /// Installs a pre-erased [`NumberFieldValueHandler`] for `on_commit`.
    pub fn on_commit_handler(mut self, handler: NumberFieldValueHandler) -> Self {
        self.on_commit = Some(handler);
        self
    }

    /// Called during pointer scrubbing with the numeric value and [`ScrubPhase`].
    pub fn on_scrub<S: 'static>(
        mut self,
        f: impl Fn(&mut S, f64, ScrubPhase, &mut Tx) + 'static,
    ) -> Self {
        self.on_scrub = Some(NumberFieldScrubHandler::new(f));
        self
    }

    /// Installs a pre-erased [`NumberFieldScrubHandler`].
    pub fn on_scrub_handler(mut self, handler: NumberFieldScrubHandler) -> Self {
        self.on_scrub = Some(handler);
        self
    }

    /// Called when the inner editor gains or loses in-window focus.
    pub fn on_focus_change<S: 'static>(
        mut self,
        f: impl Fn(&mut S, bool, &mut Tx) + 'static,
    ) -> Self {
        self.on_focus_change = Some(BoolHandler::new(f));
        self
    }

    /// Installs a pre-erased [`BoolHandler`] for focus changes.
    pub fn on_focus_change_handler(mut self, handler: BoolHandler) -> Self {
        self.on_focus_change = Some(handler);
        self
    }

    /// Intercepts keys on the focused inner editor (`El::on_input_key`).
    pub fn on_key<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_key = Some(KeyHandler::new(f));
        self
    }

    /// Installs a pre-erased [`KeyHandler`] for key interception.
    pub fn on_key_handler(mut self, handler: KeyHandler) -> Self {
        self.on_key = Some(handler);
        self
    }

    /// Computes the normalized [`NumberFieldSpec`] for the current builder settings.
    pub fn spec(&self) -> NumberFieldSpec {
        NumberFieldSpec::normalized(
            self.min,
            self.max,
            self.step,
            self.page_step,
            self.decimals,
            self.fixed_decimals,
            self.allow_empty,
        )
    }

    /// Consumes this builder into a [`NumberFieldWiring`] for wiring arbitrary custom slot
    /// layouts.
    pub fn wiring(self) -> NumberFieldWiring {
        let spec = self.spec();
        let at_min = spec.at_min(&self.state);
        let at_max = spec.at_max(&self.state);
        let invalid = (self.invalid || self.state.is_invalid()) && !self.disabled;
        NumberFieldWiring {
            spec,
            value: self.state.value,
            at_min,
            at_max,
            invalid,
            read_only: self.read_only,
            disabled: self.disabled,
            scrub: self.scrub,
            scrub_rate: normalize_scrub_rate(self.scrub_rate),
            label: self.label,
            placeholder: self.placeholder,
            description: self.description,
            lens: self.lens,
            on_change: self.on_change,
            on_commit: self.on_commit,
            on_scrub: self.on_scrub,
            on_focus_change: self.on_focus_change,
            on_key: self.on_key,
        }
    }

    /// Builds the headless number field element.
    ///
    /// When no `container`, `scrub_target`, `decrement_button`, or `increment_button` is supplied,
    /// returns the wired `role="spinbutton"` input element directly; otherwise composes the wired
    /// slots into `container` (defaulting to an unstyled `row()`).
    pub fn build(mut self) -> El {
        let input = self.input.take().unwrap_or_else(|| {
            text_input(self.state.edit(), TextStyle::new(14.0, 400.0)).single_line().key("input")
        });
        let scrub_target = self.scrub_target.take();
        let dec = self.decrement_button.take();
        let inc = self.increment_button.take();
        let container = self.container.take();
        let wiring = self.wiring();
        let input = wiring.bind_input(input);
        if container.is_none() && scrub_target.is_none() && dec.is_none() && inc.is_none() {
            return wiring.bind_scrub_observer(input);
        }
        let mut root = container.unwrap_or_else(row);
        if let Some(target) = scrub_target {
            root = root.child(wiring.bind_scrub(target));
        }
        root = root.child(input);
        if let Some(d) = dec {
            root = root.child(wiring.bind_decrement(d));
        }
        if let Some(i) = inc {
            root = root.child(wiring.bind_increment(i));
        }
        wiring.bind_scrub_observer(root)
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
