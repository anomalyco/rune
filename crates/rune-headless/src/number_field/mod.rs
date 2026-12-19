//! Headless numeric spinbutton primitive ([`NumberField`]), state container
//! ([`NumberFieldState`]), parsing/formatting/stepping rules ([`NumberFieldSpec`]), draft state
//! machine ([`DraftState`]), and sideways pointer-scrub state machine ([`ScrubState`]).

mod codec;
mod controlled;
mod decimal;
mod draft;
mod grouping;
mod handles;
mod integers;
mod scrub;
mod spec;
mod wiring;

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{
    Autofill, BoolHandler, Direction, El, InputBudget, InputMode, KeyEvent, KeyHandler, TextEdit,
    TextStyle, Tx, row, text_input,
};

pub use self::codec::{
    CodecCommitOutcome, CodecDraft, NumberFieldCodec, apply_codec_input_change, apply_codec_scrub,
    commit_codec, restore_codec_scrub, set_codec_numeric, step_codec_by,
};
pub use self::decimal::{FixedDecimalCodec, FixedDecimalError};
pub use rune::DecimalSymbols;
pub use self::draft::{DraftEffect, DraftEvent, DraftState, step as step_draft};
pub use self::handles::{
    NumberFieldLens, NumberFieldScrubHandler, NumberFieldScrubTextHandler, NumberFieldTextHandler,
    NumberFieldValueHandler,
};
pub use self::integers::{Int64Codec, Uint64Codec};
pub use self::scrub::{
    CodecScrubContext, CodecScrubEffect, CodecScrubState, DEFAULT_SCRUB_RATE, SCRUB_DEAD_ZONE,
    ScrubContext, ScrubEffect, ScrubEvent, ScrubPhase, ScrubState, normalize_scrub_rate,
    step as step_scrub, step_codec as step_codec_scrub,
};
pub use self::spec::{
    CommitOutcome, Draft, NumberFieldSpec, format_number, normalize_zero, parse_commit_number,
    parse_draft, round_to_decimals,
};
pub use self::wiring::NumberFieldWiring;

/// State for an editable [`NumberField`]: owns the [`TextEdit`] buffer alongside the last
/// accepted typed numeric value (`Option<f64>`, where `None` is an empty optional field,
/// distinct from `Some(0.0)`) and its authoritative committed canonical text (`committed_text()`).
///
/// In codec mode ([`NumberField::codec`]), [`Self::committed_text`] is the authoritative exact
/// value (distinct from live [`Self::text`] while editing), and [`Self::value`] holds an optional
/// lossy `f64` projection used for accessibility `range_value`.
#[derive(Clone, Debug, Default)]
pub struct NumberFieldState {
    pub(super) edit: TextEdit,
    pub(super) value: Option<f64>,
    pub(super) committed_text: Option<String>,
    pub(super) draft: DraftState,
    pub(super) scrub: ScrubState,
    pub(super) codec_scrub: CodecScrubState,
    last_controlled: Option<self::controlled::Controlled>,
}

impl NumberFieldState {
    /// Creates state initialized to `value`. Non-finite values are treated as empty (`None`),
    /// and `-0.0` is normalized to `0.0`.
    pub fn new(value: Option<f64>) -> NumberFieldState {
        let value = value.filter(|v| v.is_finite()).map(normalize_zero);
        let text = value
            .map(|v| format_number(v, None, false))
            .unwrap_or_default();
        let committed_text = value.map(|_| text.clone());
        NumberFieldState {
            edit: TextEdit::new(&text),
            value,
            committed_text,
            draft: DraftState::Synced,
            scrub: ScrubState::Idle,
            codec_scrub: CodecScrubState::Idle,
            last_controlled: None,
        }
    }

    /// Creates state initialized from exact canonical text for codec mode (`""` yields an empty
    /// state). [`Self::value`] starts as `None` and is projected via
    /// [`NumberFieldCodec::to_f64`] when wired or edited; use [`Self::with_codec`] to canonicalize
    /// and project immediately.
    pub fn from_text(text: impl Into<String>) -> NumberFieldState {
        let text = text.into();
        let committed_text = (!text.is_empty()).then_some(text.clone());
        NumberFieldState {
            edit: TextEdit::new(&text),
            value: None,
            committed_text,
            draft: DraftState::Synced,
            scrub: ScrubState::Idle,
            codec_scrub: CodecScrubState::Idle,
            last_controlled: None,
        }
    }

    /// Creates state canonicalized through `codec` with its optional lossy `f64` projection
    /// populated immediately.
    pub fn with_codec(text: Option<&str>, codec: &dyn NumberFieldCodec) -> NumberFieldState {
        let mut s = NumberFieldState::empty();
        s.set_with_codec(text, codec);
        s
    }

    /// Creates an empty state (`value() == None`, distinct from `Some(0.0)`).
    pub fn empty() -> NumberFieldState {
        NumberFieldState::default()
    }

    /// The last accepted typed numeric value (`None` when empty, distinct from `Some(0.0)`).
    ///
    /// In codec mode, this is an optional lossy `f64` projection used for accessibility
    /// `range_value`; decode exact values from [`Self::committed_text`].
    pub fn value(&self) -> Option<f64> {
        self.value
    }

    /// Convenience accessor for integer fields: rounds [`Self::value`] to `i64`.
    pub fn as_i64(&self) -> Option<i64> {
        self.value.map(|v| v.round() as i64)
    }

    /// The authoritative last accepted/committed canonical text (`None` when empty, distinct from
    /// `Some("0")` and distinct from the live uncommitted [`Self::text`] buffer while typing).
    pub fn committed_text(&self) -> Option<&str> {
        self.committed_text.as_deref()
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
        self.committed_text.is_none() && self.value.is_none()
    }

    /// Whether the inner editor currently has keyboard focus.
    pub fn is_focused(&self) -> bool {
        self.edit.focused
    }

    /// Whether a sideways pointer-scrub gesture is currently pending or active.
    pub fn is_scrubbing(&self) -> bool {
        !matches!(self.scrub, ScrubState::Idle)
            || !matches!(self.codec_scrub, CodecScrubState::Idle)
    }

    /// Whether the current draft text is unparseable, exceeds configured decimal places, or lies
    /// outside configured bounds before commit.
    pub fn is_invalid(&self) -> bool {
        self.draft.is_invalid()
    }

    /// Whether `self.value` is authoritative and `self.edit.text` has not been edited since
    /// construction or the last settled value (so locale switches never misparse stale ASCII
    /// `"1.5"` under a dot-grouped locale like `de-DE`).
    pub(super) fn is_pristine(&self) -> bool {
        matches!(self.draft, DraftState::Synced)
            && self.value.is_some()
            && self.committed_text.as_deref() == Some(self.edit.text.as_str())
    }

    /// Programmatically sets the value and updates the editor text to match, clearing any draft
    /// validation error.
    pub fn set_value(&mut self, value: Option<f64>) {
        let value = value.filter(|v| v.is_finite()).map(normalize_zero);
        let text = value
            .map(|v| format_number(v, None, false))
            .unwrap_or_default();
        self.set_value_formatted(value, text);
    }

    /// Programmatically sets the value alongside explicit formatted display text.
    #[inline]
    pub fn set_value_formatted(&mut self, value: Option<f64>, text: impl Into<String>) {
        self.set_value_formatted_string(value, text.into());
    }

    /// Non-generic body of [`NumberFieldState::set_value_formatted`]: clones `text` only when
    /// the editor also needs its own copy.
    fn set_value_formatted_string(&mut self, value: Option<f64>, text: String) {
        self.value = value.filter(|v| v.is_finite()).map(normalize_zero);
        let keep = self.value.is_some() || !text.is_empty();
        if self.edit.text != text {
            self.committed_text = keep.then(|| text.clone());
            self.edit.replace_text(text);
        } else {
            self.committed_text = keep.then_some(text);
        }
        draft::step(&mut self.draft, DraftEvent::Settled);
    }

    /// Programmatically sets the authoritative committed canonical text (`None` clears the field)
    /// alongside an optional lossy `f64` projection, updates the editor text, and clears any
    /// draft validation error.
    pub fn set_committed_text(&mut self, text: Option<&str>, approx_value: Option<f64>) {
        let display = text.unwrap_or("");
        if self.edit.text != display {
            self.edit.replace_text(display.to_owned());
        }
        self.value = if text.is_some() {
            approx_value.filter(|v| v.is_finite()).map(normalize_zero)
        } else {
            None
        };
        self.committed_text = text.map(str::to_owned);
        draft::step(&mut self.draft, DraftEvent::Settled);
    }

    /// Programmatically canonicalizes `text` through `codec`, updates both
    /// [`Self::committed_text`] and the lossy [`Self::value`] projection, replaces the editor
    /// text, and clears any draft validation error.
    pub fn set_with_codec(&mut self, text: Option<&str>, codec: &dyn NumberFieldCodec) {
        let canonical = text.and_then(|t| codec.commit(t, None));
        let approx = codec::project_f64(codec, canonical.as_deref());
        self.set_committed_text(canonical.as_deref(), approx);
    }

    /// Like [`Self::set_with_codec`], but keeps invalid, disallowed-empty, out-of-bounds,
    /// excess-precision, or non-committable drafts untouched with [`DraftState::Invalid`] without
    /// altering [`Self::committed_text`] or [`Self::value`]. Returns `true` when accepted.
    pub fn set_with_codec_preserving_invalid(
        &mut self,
        text: Option<&str>,
        codec: &dyn NumberFieldCodec,
    ) -> bool {
        let display = text.unwrap_or("");
        if self.edit.text != display {
            self.edit.replace_text(display.to_owned());
        }
        draft::step(&mut self.draft, DraftEvent::Edited { invalid: false });
        codec::commit_codec_with_options(codec, self, true, true).committed_text.is_some()
    }
}

macro_rules! nf_setters {
    (@value $($(#[$doc:meta])* $name:ident($arg:ident: $ty:ty);)*) => { $(
        $(#[$doc])*
        pub fn $name(mut self, $arg: $ty) -> Self {
            self.$name = $arg;
            self
        }
    )* };
    (@some $($(#[$doc:meta])* $name:ident($arg:ident: $ty:ty);)*) => { $(
        $(#[$doc])*
        pub fn $name(mut self, $arg: $ty) -> Self {
            self.$name = Some($arg);
            self
        }
    )* };
    (@string $($(#[$doc:meta])* $name:ident($arg:ident);)*) => { $(
        $(#[$doc])*
        pub fn $name(mut self, $arg: impl Into<String>) -> Self {
            self.$name = Some($arg.into());
            self
        }
    )* };
    (@tx_triple $(
        $(#[$doc:meta])*
        $name:ident / $tx_name:ident / $handler_name:ident : $val_ty:ty => $handler_ty:ty;
    )*) => { $(
        $(#[$doc])*
        pub fn $name<S: 'static>(self, f: impl Fn(&mut S, $val_ty) + 'static) -> Self {
            self.$tx_name(move |s: &mut S, v, _| f(s, v))
        }
        #[doc = concat!("[`Self::", stringify!($name), "`] with access to [`Tx`].")]
        pub fn $tx_name<S: 'static>(
            mut self,
            f: impl Fn(&mut S, $val_ty, &mut Tx) + 'static,
        ) -> Self {
            self.$name = Some(<$handler_ty>::new(f));
            self
        }
        #[doc = concat!(
            "Installs a pre-erased [`",
            stringify!($handler_ty),
            "`] for `",
            stringify!($name),
            "`.",
        )]
        pub fn $handler_name(mut self, handler: $handler_ty) -> Self {
            self.$name = Some(handler);
            self
        }
    )* };
    (@handler_pair $(
        $(#[$doc:meta])*
        $name:ident / $handler_name:ident : ($($arg_ty:ty),+) $(-> $ret:ty)? => $handler_ty:ty;
    )*) => { $(
        $(#[$doc])*
        pub fn $name<S: 'static>(
            mut self,
            f: impl Fn(&mut S, $($arg_ty),+) $(-> $ret)? + 'static,
        ) -> Self {
            self.$name = Some(<$handler_ty>::new(f));
            self
        }
        #[doc = concat!("Installs a pre-erased [`", stringify!($handler_ty), "`].")]
        pub fn $handler_name(mut self, handler: $handler_ty) -> Self {
            self.$name = Some(handler);
            self
        }
    )* };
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
    preserve_invalid_draft: bool,
    decimal_separator: char,
    alternate_decimal_separator: Option<char>,
    grouping_separator: Option<char>,
    controlled: Option<self::controlled::Controlled>,
    select_all_on_focus: Option<bool>,
    drag_selection: Option<bool>,
    accepts_text_drop: Option<bool>,
    input_budget: Option<InputBudget>,
    input_mode: Option<InputMode>,
    autofill: Option<Autofill>,
    dir: Option<Direction>,
    label: Option<String>,
    placeholder: Option<String>,
    description: Option<String>,
    invalid: bool,
    read_only: bool,
    required: Option<bool>,
    disabled: bool,
    scrub: bool,
    scrub_rate: f32,
    input: Option<El>,
    scrub_target: Option<El>,
    decrement_button: Option<El>,
    increment_button: Option<El>,
    container: Option<El>,
    codec: Option<Rc<dyn NumberFieldCodec>>,
    lens: Option<NumberFieldLens>,
    on_change: Option<NumberFieldValueHandler>,
    on_change_text: Option<NumberFieldTextHandler>,
    on_commit: Option<NumberFieldValueHandler>,
    on_commit_text: Option<NumberFieldTextHandler>,
    on_scrub: Option<NumberFieldScrubHandler>,
    on_scrub_text: Option<NumberFieldScrubTextHandler>,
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
            preserve_invalid_draft: false,
            decimal_separator: '.',
            alternate_decimal_separator: None,
            grouping_separator: None,
            controlled: None,
            select_all_on_focus: None,
            drag_selection: None,
            accepts_text_drop: None,
            input_budget: None,
            input_mode: None,
            autofill: None,
            dir: None,
            label: None,
            placeholder: None,
            description: None,
            invalid: false,
            read_only: false,
            required: None,
            disabled: false,
            scrub: false,
            scrub_rate: DEFAULT_SCRUB_RATE,
            input: None,
            scrub_target: None,
            decrement_button: None,
            increment_button: None,
            container: None,
            codec: None,
            lens: None,
            on_change: None,
            on_change_text: None,
            on_commit: None,
            on_commit_text: None,
            on_scrub: None,
            on_scrub_text: None,
            on_focus_change: None,
            on_key: None,
        }
    }

    /// The snapshot [`NumberFieldState`] held by this builder.
    pub fn state(&self) -> &NumberFieldState {
        &self.state
    }

    /// The configured fallback placeholder text, if any.
    pub fn placeholder_text(&self) -> Option<&str> {
        self.placeholder.as_deref()
    }

    /// Installs a non-generic [`NumberFieldCodec`] owning live draft validity, commit formatting,
    /// bounds (`at_min`/`at_max`), and discrete stepping. Takes precedence over `min`, `max`,
    /// `step`, `page_step`, `decimals`, `fixed_decimals`, `allow_empty`,
    /// `decimal_separator`, and `alternate_decimal_separator`.
    pub fn codec(mut self, codec: impl NumberFieldCodec + 'static) -> Self {
        self.codec = Some(Rc::new(codec));
        self
    }

    /// Installs a pre-boxed shared [`NumberFieldCodec`] without extra `Rc` wrapping.
    pub fn codec_shared(mut self, codec: Rc<dyn NumberFieldCodec>) -> Self {
        self.codec = Some(codec);
        self
    }

    /// Sets both inclusive minimum and maximum bounds.
    pub fn range(mut self, range: RangeInclusive<f64>) -> Self {
        self.min = Some(*range.start());
        self.max = Some(*range.end());
        self
    }

    /// Restricts the field to whole numbers (shorthand for `.decimals(0)`).
    pub fn integer(self) -> Self {
        self.decimals(0)
    }

    /// Sets the decimal separator character used when formatting and accepted alongside `'.'`
    /// while parsing (default `'.'`).
    ///
    /// ASCII digits, signs (`'+'`, `'-'`), whitespace, and control characters fall back to `'.'`.
    pub fn decimal_separator(mut self, sep: char) -> Self {
        self.decimal_separator = self::spec::sanitize_decimal_separator(sep);
        self
    }

    /// Sets an alternate decimal separator accepted during draft and commit parsing alongside
    /// `decimal_separator` and `'.'`, without changing formatted output.
    pub fn alternate_decimal_separator(mut self, sep: char) -> Self {
        self.alternate_decimal_separator = self::spec::sanitize_alternate_decimal_separator(sep);
        self
    }

    /// Sets the optional thousands-grouping separator formatted on commit/step/scrub/idle sync
    /// and accepted during input (default `None`).
    pub fn grouping_separator(mut self, sep: Option<char>) -> Self {
        self.grouping_separator = self::grouping::sanitize_grouping_separator(sep);
        self
    }

    /// Applies both decimal and grouping separators from `symbols`.
    pub fn decimal_symbols(mut self, symbols: DecimalSymbols) -> Self {
        self.decimal_separator = self::spec::sanitize_decimal_separator(symbols.decimal);
        self.grouping_separator = self::grouping::sanitize_grouping_separator(symbols.grouping);
        self
    }

    /// Derives decimal and grouping separators from a BCP 47 or POSIX locale tag via
    /// [`DecimalSymbols::from_locale`].
    pub fn locale(self, locale: &str) -> Self {
        self.decimal_symbols(DecimalSymbols::from_locale(locale))
    }

    /// Binds a canonical external numeric value while leaving app-owned [`NumberFieldState`]
    /// explicit: renders `value` while unfocused and not scrubbing, and lazily syncs state before
    /// focus, edit, step, scrub, or assistive updates without overwriting active drafts.
    pub fn controlled_value(mut self, value: Option<f64>) -> Self {
        self.controlled = Some(self::controlled::Controlled::Value(value));
        self
    }

    /// Binds canonical external text verbatim (for precision-preserving drafts or codec mode):
    /// renders `text` while unfocused and not scrubbing, and lazily syncs state before focus,
    /// edit, step, scrub, or assistive updates without overwriting active drafts.
    pub fn controlled_text(mut self, text: Option<&str>) -> Self {
        self.controlled = Some(self::controlled::Controlled::Text(text.map(str::to_owned)));
        self
    }

    nf_setters!(@some
        /// Sets the inclusive minimum value.
        min(min: f64);
        /// Sets the inclusive maximum value.
        max(max: f64);
        /// Sets the page-step increment (default `step * 10.0`).
        page_step(step: f64);
        /// Sets the maximum fractional decimal places (0 for integers).
        decimals(decimals: u8);
        /// Marks the spinbutton as required before submitting (`aria-required`,
        /// [`El::required`](rune::El::required)). Unset by default.
        required(required: bool);
        /// Sets an explicit length budget on the inner editor
        /// ([`El::input_budget`](rune::El::input_budget)).
        input_budget(budget: InputBudget);
        /// Sets the virtual keyboard layout / input mode hint on the inner editor
        /// ([`El::input_mode`](rune::El::input_mode)).
        input_mode(mode: InputMode);
        /// Sets the browser and OS autofill hint on the inner editor
        /// ([`El::autofill`](rune::El::autofill)).
        autofill(hint: Autofill);
        /// Sets the text direction on the inner editor ([`El::dir`](rune::El::dir)).
        dir(dir: Direction);
        /// Selects all text on keyboard focus (`Tab`), `autofocus`, or programmatic focus while
        /// leaving pointer clicks to place the caret where clicked. Off by default.
        select_all_on_focus(on: bool);
        /// Whether dragging inside a non-empty selection starts a built-in text drag
        /// ([`El::drag_selection`](rune::El::drag_selection)). On by default (`true`).
        drag_selection(on: bool);
        /// Whether dropping plain text inserts it into the inner editor
        /// ([`El::accepts_text_drop`](rune::El::accepts_text_drop)). On by default (`true`).
        accepts_text_drop(on: bool);
        /// Supplies the custom inner `text_input` [`El`] used by [`Self::build`].
        input(input: El);
        /// Supplies an optional scrub-handle [`El`] wired by [`Self::build`].
        scrub_target(target: El);
        /// Supplies an optional decrement button [`El`] wired by [`Self::build`].
        decrement_button(button: El);
        /// Supplies an optional increment button [`El`] wired by [`Self::build`].
        increment_button(button: El);
        /// Supplies a custom outer container [`El`] for [`Self::build`].
        container(container: El);
    );

    nf_setters!(@value
        /// Sets the single-step increment (default `1.0`).
        step(step: f64);
        /// Pads trailing zeros when [`Self::decimals`] is set (default `false`).
        fixed_decimals(fixed: bool);
        /// Whether clearing the field yields `None` (default `true`).
        allow_empty(allow: bool);
        /// When `true`, committing an invalid, disallowed-empty, out-of-bounds, excess-decimals,
        /// or non-committable intermediate (`"-"`, `"."`) draft on blur or `Enter` keeps the
        /// user's text untouched and marks the field invalid instead of clamping or reverting.
        /// Default `false`.
        preserve_invalid_draft(preserve: bool);
        /// Marks the field invalid (combined with [`NumberFieldState::is_invalid`] when enabled).
        invalid(invalid: bool);
        /// Marks the field read-only (focusable/selectable, no editing/stepping/scrubbing handlers).
        read_only(read_only: bool);
        /// Disables the field and drops all interactive handlers.
        disabled(disabled: bool);
        /// Enables sideways pointer scrubbing (default `false`).
        scrub(enabled: bool);
        /// Horizontal pointer travel in window points per `step` while scrubbing (default `4.0`).
        scrub_rate(points_per_step: f32);
    );

    nf_setters!(@string
        /// Accessible label (`aria-label`).
        label(label);
        /// Fallback accessible name used when [`Self::label`] is absent or empty.
        placeholder(placeholder);
        /// Accessible description (`aria-description`).
        description(description);
    );

    /// Binds this field to its [`NumberFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut NumberFieldState + 'static,
    ) -> Self {
        self.lens = Some(NumberFieldLens::new(f));
        self
    }

    /// Binds this field to a [`NumberFieldState`] that may no longer exist when an event arrives
    /// (for example inside an `Option<Dialog>` closed earlier in the same turn, or a removed `Vec`
    /// row).
    ///
    /// Returning `None` cleanly drops the event or focus sync without mutating state, matching
    /// [`El::on_edit_opt`](rune::El::on_edit_opt).
    pub fn on_edit_opt<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut NumberFieldState> + 'static,
    ) -> Self {
        self.lens = Some(NumberFieldLens::new_opt(f));
        self
    }

    /// Installs a pre-erased [`NumberFieldLens`].
    pub fn on_edit_lens(mut self, lens: NumberFieldLens) -> Self {
        self.lens = Some(lens);
        self
    }

    nf_setters!(@tx_triple
        /// Called whenever the accepted typed value changes.
        on_change / on_change_tx / on_change_handler : Option<f64> => NumberFieldValueHandler;
        /// Called when the user commits a value via Enter, blur after editing, stepping, or assistive
        /// numeric `SetValue`.
        on_commit / on_commit_tx / on_commit_handler : Option<f64> => NumberFieldValueHandler;
        /// Called whenever the authoritative committed canonical text changes (`None` when empty).
        on_change_text / on_change_text_tx / on_change_text_handler : Option<&str> => NumberFieldTextHandler;
        /// Called on commit (Enter, blur after editing, stepping, or assistive `SetValue`) with the
        /// authoritative committed canonical text (`None` when empty).
        on_commit_text / on_commit_text_tx / on_commit_text_handler : Option<&str> => NumberFieldTextHandler;
    );

    nf_setters!(@handler_pair
        /// Called during pointer scrubbing with the numeric value and [`ScrubPhase`].
        on_scrub / on_scrub_handler : (f64, ScrubPhase, &mut Tx) => NumberFieldScrubHandler;
        /// Called during pointer scrubbing with the authoritative canonical text (`None` when empty)
        /// and [`ScrubPhase`].
        on_scrub_text / on_scrub_text_handler : (Option<&str>, ScrubPhase, &mut Tx) => NumberFieldScrubTextHandler;
        /// Called when the inner editor gains or loses in-window focus.
        on_focus_change / on_focus_change_handler : (bool, &mut Tx) => BoolHandler;
        /// Intercepts keys on the focused inner editor (`El::on_input_key`).
        on_key / on_key_handler : (&KeyEvent, &mut Tx) -> bool => KeyHandler;
    );

    /// Computes the normalized [`NumberFieldSpec`] for the current builder settings.
    pub fn spec(&self) -> NumberFieldSpec {
        let mut spec = NumberFieldSpec::normalized(
            self.min,
            self.max,
            self.step,
            self.page_step,
            self.decimals,
            self.fixed_decimals,
            self.allow_empty,
        )
        .decimal_separator(self.decimal_separator);
        if let Some(alt) = self.alternate_decimal_separator {
            spec = spec.alternate_decimal_separator(alt);
        }
        spec
    }

    /// Consumes this builder into a [`NumberFieldWiring`] for wiring arbitrary custom slot
    /// layouts.
    pub fn wiring(self) -> NumberFieldWiring {
        let spec = self.spec();
        let grouping = self.grouping_separator;
        let mut state = self.state;
        if let Some(ctrl) = &self.controlled {
            self::controlled::sync_if_idle(
                &mut state,
                ctrl,
                spec,
                grouping,
                self.codec.as_deref(),
                self.preserve_invalid_draft,
            );
        } else if self.codec.is_none() && !state.is_focused() && !state.is_scrubbing() {
            spec.sync_pristine_with_grouping(&mut state, grouping);
        }
        let (value, at_min, at_max, a11y_bounds, a11y_step) = match &self.codec {
            Some(codec) => {
                let eff = codec::effective_codec_text(codec.as_ref(), &state);
                let eff_ref = eff.as_deref();
                let projected = codec::project_f64(codec.as_ref(), state.committed_text.as_deref());
                let bounds = codec
                    .range_f64()
                    .filter(|&(lo, hi)| lo.is_finite() && hi.is_finite() && lo <= hi)
                    .map(|(lo, hi)| (normalize_zero(lo), normalize_zero(hi)));
                let step = codec.step_f64().filter(|s| s.is_finite() && *s > 0.0);
                (
                    projected,
                    codec.at_min(eff_ref),
                    codec.at_max(eff_ref),
                    bounds,
                    step,
                )
            }
            None => (
                state.value,
                spec.at_min_with_grouping(&state, grouping),
                spec.at_max_with_grouping(&state, grouping),
                spec.finite_bounds(),
                Some(spec.step),
            ),
        };
        let invalid = (self.invalid || state.is_invalid()) && !self.disabled;
        NumberFieldWiring {
            spec,
            grouping_separator: grouping,
            codec: self.codec,
            display_edit: state.edit,
            controlled: self.controlled,
            preserve_invalid_draft: self.preserve_invalid_draft,
            select_all_on_focus: self.select_all_on_focus,
            drag_selection: self.drag_selection,
            accepts_text_drop: self.accepts_text_drop,
            input_budget: self.input_budget,
            input_mode: self.input_mode,
            autofill: self.autofill,
            dir: self.dir,
            value,
            a11y_bounds,
            a11y_step,
            at_min,
            at_max,
            invalid,
            read_only: self.read_only,
            required: self.required,
            disabled: self.disabled,
            scrub: self.scrub,
            scrub_rate: normalize_scrub_rate(self.scrub_rate),
            label: self.label,
            placeholder: self.placeholder,
            description: self.description,
            lens: self.lens,
            on_change: self.on_change,
            on_change_text: self.on_change_text,
            on_commit: self.on_commit,
            on_commit_text: self.on_commit_text,
            on_scrub: self.on_scrub,
            on_scrub_text: self.on_scrub_text,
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
        let custom_input = self.input.take();
        let scrub_target = self.scrub_target.take();
        let dec = self.decrement_button.take();
        let inc = self.increment_button.take();
        let container = self.container.take();
        let wiring = self.wiring();
        let input = custom_input.unwrap_or_else(|| {
            text_input(wiring.display_edit(), TextStyle::new(14.0, 400.0))
                .single_line()
                .key("input")
        });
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

#[cfg(test)]
#[path = "codec_tests.rs"]
mod codec_tests;

#[cfg(test)]
#[path = "controlled_tests.rs"]
mod controlled_tests;

#[cfg(test)]
#[path = "opt_tests.rs"]
mod opt_tests;

#[cfg(test)]
#[path = "locale_tests.rs"]
mod locale_tests;

#[cfg(test)]
#[path = "decimal_tests.rs"]
mod decimal_tests;
