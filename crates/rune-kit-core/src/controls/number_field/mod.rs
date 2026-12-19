//! Editable numeric input (`role="spinbutton"`) with integer and decimal entry, optional
//! bounds, step and page-step increments, empty optional values distinct from zero, editable
//! intermediate text (such as `-` or `1.`), optional prefix/suffix labels, and optional
//! increment/decrement buttons.
//!
//! Parsing, formatting, clamping, draft/scrub state machines, and WAI-ARIA/handler wiring are
//! delegated to [`crate::headless::NumberField`] as the single source of truth.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{CaretStyle, Color, El, Icon, KeyEvent, SelectionStyle, TextStyle, Tx, el, icon, row, text, text_input};

use crate::controls::text_input::{field_shell, kit_rich_style};
use crate::controls::time_field::field_look_setters;
#[cfg(feature = "extra-widgets")]
use crate::headless::number_field::{NumberFieldLens, NumberFieldValueHandler};
use crate::headless::number_field::NumberFieldWiring;
pub use crate::headless::{
    CodecDraft, DecimalSymbols, FixedDecimalCodec, FixedDecimalError, Int64Codec, NumberFieldCodec,
    NumberFieldScrubTextHandler, NumberFieldState, NumberFieldTextHandler, ScrubPhase, Uint64Codec,
};
use crate::{Kit, State, glyphs, headless};

macro_rules! delegate_number_field_setters {
    ($($(#[$doc:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),*);)*) => { $(
        $(#[$doc])*
        $vis fn $name(mut self, $($arg: $ty),*) -> Self {
            self.inner = self.inner.$name($($arg),*);
            self
        }
    )* };
    (@generic $($(#[$doc:meta])* pub fn $name:ident<$S:ident: 'static>($arg:ident: $ty:ty);)*) => { $(
        $(#[$doc])*
        pub fn $name<$S: 'static>(mut self, $arg: $ty) -> Self {
            self.inner = self.inner.$name($arg);
            self
        }
    )* };
}

/// An editable numeric input (`role="spinbutton"`) styled with `Kit::field_metrics`.
///
/// Supports integer and decimal entry, optional minimum/maximum bounds, configurable step and
/// page-step increments, optional empty values (`None`) distinct from `0`, editable intermediate
/// text (`-`, `.`, `1.`), clamping and reformatting on Enter or blur, `Up`/`Down` and
/// `PageUp`/`PageDown` stepping while leaving `Left`/`Right` to move the caret, optional
/// leading prefix / trailing unit suffix, optional `−` / `+` stepper buttons, and AccessKit
/// `SpinButton` semantics (`Increment`, `Decrement`, and numeric or text `SetValue`).
///
/// Wrap in [`crate::Field`] and pass `.width(None)` for a visible form label and help text;
/// [`Self::label`] and [`Self::description`] are accessibility-only, matching [`crate::TextInput`].
///
/// ```
/// # use rune_kit_core::{Kit, NumberField, NumberFieldState};
/// struct App { interval: NumberFieldState }
/// # let s = App { interval: NumberFieldState::new(Some(15.0)) };
/// # let k = &Kit::neutral(true);
/// let el = NumberField::new(&s.interval)
///     .label("Interval")
///     .range(1.0..=60.0)
///     .step(1.0)
///     .integer()
///     .suffix("s")
///     .stepper(true)
///     .on_edit(|s: &mut App| &mut s.interval)
///     .build(k);
/// # let _ = el;
/// ```
pub struct NumberField {
    inner: headless::NumberField,
    prefix: Option<String>,
    suffix: Option<String>,
    stepper: bool,
    scrub_whole_field: bool,
    large: bool,
    style: Option<TextStyle>,
    height: Option<f32>,
    width: Option<f32>,
    plain: bool,
    autofocus: bool,
    caret_color: Option<Color>,
    caret_blink: Option<bool>,
    caret_style: Option<CaretStyle>,
    selection_color: Option<Color>,
    selection_style: Option<SelectionStyle>,
    visual_state: State,
}

impl NumberField {
    /// Creates a number field displaying `state`. Defaults to unbounded decimals, `step = 1.0`,
    /// `allow_empty(true)`, width `Some(160.0)`, and no stepper buttons.
    pub fn new(state: &NumberFieldState) -> NumberField {
        NumberField {
            inner: headless::NumberField::new(state).select_all_on_focus(false),
            prefix: None,
            suffix: None,
            stepper: false,
            scrub_whole_field: false,
            large: false,
            style: None,
            height: None,
            width: Some(160.0),
            plain: false,
            autofocus: false,
            caret_color: None,
            caret_blink: None,
            caret_style: None,
            selection_color: None,
            selection_style: None,
            visual_state: State::Rest,
        }
    }

    delegate_number_field_setters!(
        /// Installs a non-generic [`NumberFieldCodec`] for exact (non-`f64`) values. Takes precedence
        /// over `min`, `max`, `step`, `page_step`, `decimals`, `fixed_decimals`, `allow_empty`,
        /// `decimal_separator`, and `alternate_decimal_separator`.
        pub fn codec(codec: impl NumberFieldCodec + 'static);
        /// Installs a pre-boxed shared [`NumberFieldCodec`] without extra `Rc` wrapping.
        pub fn codec_shared(codec: Rc<dyn NumberFieldCodec>);
        /// Sets the inclusive minimum value. Values below `min` stay editable while typing and clamp on
        /// commit (Enter or blur) and stepping.
        pub fn min(min: f64);
        /// Sets the inclusive maximum value. Values above `max` stay editable while typing and clamp on
        /// commit (Enter or blur) and stepping.
        pub fn max(max: f64);
        /// Sets both inclusive minimum and maximum bounds.
        pub fn range(range: RangeInclusive<f64>);
        /// Sets the increment used by `Up`/`Down`, stepper buttons, and assistive `Increment`/`Decrement`
        /// (default `1.0`). Non-finite or non-positive values fall back to `1.0`.
        pub fn step(step: f64);
        /// Sets the increment used by `PageUp`/`PageDown` (defaults to `step * 10.0`).
        pub fn page_step(step: f64);
        /// Sets the maximum fractional decimal places (0 for whole numbers). Excess fractional digits
        /// stay editable while typing and round on commit or stepping.
        pub fn decimals(decimals: u8);
        /// Restricts the field to whole numbers (shorthand for `.decimals(0)`).
        pub fn integer();
        /// When `true` and [`Self::decimals`] is set, pads trailing zeros on commit and stepping
        /// (for example `1.5` becomes `"1.50"` with `.decimals(2)`). Default `false`.
        pub fn fixed_decimals(fixed: bool);
        /// Whether clearing the field produces `None` (default `true`, distinct from `Some(0.0)`).
        /// When `false`, committing an empty field restores the last accepted value.
        pub fn allow_empty(allow: bool);
        /// When `true`, committing an invalid, disallowed-empty, out-of-bounds, excess-decimals,
        /// or non-committable intermediate (`"-"`, `"."`) draft on blur or `Enter` keeps the
        /// user's text untouched and marks the field invalid instead of clamping or reverting.
        /// Default `false`.
        pub fn preserve_invalid_draft(preserve: bool);
        /// Sets the decimal separator character used when formatting, stepping, scrubbing, and
        /// committing, while accepting either the configured separator or `'.'` (at most one total)
        /// during draft and commit parsing. Default `'.'`.
        ///
        /// ASCII digits, signs (`'+'`, `'-'`), whitespace, and control characters fall back to `'.'`.
        pub fn decimal_separator(sep: char);
        /// Sets an alternate decimal separator accepted during draft and commit parsing alongside
        /// [`Self::decimal_separator`] and `'.'`, without changing formatted output (for example,
        /// accepting `','` from European/Turkish numpads while keeping canonical `'.'` formatting).
        pub fn alternate_decimal_separator(sep: char);
        /// Sets the optional thousands-grouping separator formatted on commit, step, scrub, and
        /// idle sync, and accepted during input (default `None`).
        pub fn grouping_separator(sep: Option<char>);
        /// Applies both decimal and thousands-grouping separators from `symbols`.
        pub fn decimal_symbols(symbols: DecimalSymbols);
        /// Derives decimal and thousands-grouping separators from a BCP 47 or POSIX locale tag via
        /// [`DecimalSymbols::from_locale`].
        pub fn locale(locale: &str);
        /// Binds a canonical external numeric value over the app-owned [`NumberFieldState`]: renders
        /// `value` while unfocused and not scrubbing, and lazily syncs state before focus, edit, step,
        /// scrub, or assistive updates without overwriting active drafts.
        pub fn controlled_value(value: Option<f64>);
        /// Binds canonical external text verbatim over the app-owned [`NumberFieldState`]: renders
        /// `text` while unfocused and not scrubbing, and lazily syncs state before focus, edit, step,
        /// scrub, or assistive updates without overwriting active drafts.
        pub fn controlled_text(text: Option<&str>);
        /// Placeholder text shown when the field is empty.
        pub fn placeholder(placeholder: impl Into<String>);
        /// Accessible name for the control (not drawn; wrap in [`crate::Field`] for a visible label).
        pub fn label(label: impl Into<String>);
        /// Accessible description for the control (not drawn).
        pub fn description(description: impl Into<String>);
        /// Marks the field invalid in addition to internal validation.
        pub fn invalid(invalid: bool);
        /// Keeps focus, caret, and navigation while refusing edits, stepping, and clearing.
        pub fn read_only(read_only: bool);
        /// Marks the inner spinbutton as required before submitting (`aria-required`,
        /// [`El::required`](rune::El::required)). Unset by default.
        pub fn required(required: bool);
        /// Length budget with explicit counting unit and enforcement scope
        /// ([`El::input_budget`](rune::El::input_budget)).
        pub fn input_budget(budget: rune::InputBudget);
        /// Virtual keyboard layout and input mode hint ([`El::input_mode`](rune::El::input_mode)).
        pub fn input_mode(mode: rune::InputMode);
        /// Browser and OS autofill hint ([`El::autofill`](rune::El::autofill), HTML `autocomplete`).
        pub fn autofill(hint: rune::Autofill);
        /// Text direction of the inner editor ([`El::dir`](rune::El::dir)).
        pub fn dir(dir: rune::Direction);
        /// Enables sideways pointer scrubbing (default `false`).
        ///
        /// When a non-empty [`Self::prefix`] is set, dragging the prefix sideways adjusts the value
        /// (both focused and unfocused). When no prefix is set, dragging anywhere on the unfocused
        /// field scrubs while clicking without movement focuses the editor for typing and selection.
        pub fn scrub(enabled: bool);
        /// Horizontal pointer travel in window points per `step` while scrubbing (default `4.0`).
        /// Non-finite or non-positive values fall back to `4.0`.
        pub fn scrub_rate(points_per_step: f32);
        /// Select all text when focused via keyboard (`Tab`), `autofocus`, or programmatic focus,
        /// leaving pointer clicks to place the caret where clicked
        /// ([`El::select_all_on_focus`](rune::El::select_all_on_focus)). Off by default (`false`).
        pub fn select_all_on_focus(on: bool);
        /// Whether dragging inside a non-empty selection starts a built-in text drag
        /// ([`El::drag_selection`](rune::El::drag_selection)). On by default (`true`).
        pub fn drag_selection(on: bool);
        /// Whether dropping plain text inserts it into the inner editor
        /// ([`El::accepts_text_drop`](rune::El::accepts_text_drop)). On by default (`true`).
        pub fn accepts_text_drop(on: bool);
        #[cfg(feature = "extra-widgets")]
        pub(crate) fn on_edit_lens(lens: NumberFieldLens);
        #[cfg(feature = "extra-widgets")]
        pub(crate) fn on_change_handler(handler: NumberFieldValueHandler);
        #[cfg(feature = "extra-widgets")]
        pub(crate) fn on_commit_handler(handler: NumberFieldValueHandler);
    );

    /// Muted prefix displayed before the editable digits (for example `"$"`).
    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = Some(prefix.into());
        self
    }

    /// Muted unit or suffix displayed after the editable digits (for example `"ms"`, `"px"`, `"%"`).
    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        self.suffix = Some(suffix.into());
        self
    }

    /// Shows compact `−` and `+` stepper buttons inside the trailing edge of the box.
    /// Buttons stay out of the Tab order and preserve focus in the field when pressed.
    pub fn stepper(mut self, show: bool) -> Self {
        self.stepper = show;
        self
    }

    /// Allows dragging anywhere on the unfocused field to scrub (Blender / egui `DragValue`
    /// style), even when [`Self::prefix`] is also set. Clicking without movement focuses the
    /// field for typing and mouse drag-selection; once focused, dragging inside the digits
    /// selects text while any prefix handle still scrubs.
    pub fn scrub_whole_field(mut self, whole: bool) -> Self {
        self.scrub_whole_field = whole;
        if whole {
            self.inner = self.inner.scrub(true);
        }
        self
    }

    field_look_setters!(large, text_style, height, width, plain);

    /// Overrides the insertion caret colour, keeping the kit's selection highlight
    /// ([`El::caret_color`](rune::El::caret_color)). Defaults to the field's text colour.
    pub fn caret_color(mut self, color: Color) -> Self {
        self.caret_color = Some(color);
        self
    }

    /// Whether the insertion caret blinks while focused ([`El::caret_blink`](rune::El::caret_blink)).
    /// On by default; pass `false` for a steady caret.
    pub fn caret_blink(mut self, on: bool) -> Self {
        self.caret_blink = Some(on);
        self
    }

    /// Configures the insertion caret's geometry and optional smooth pulse animation
    /// ([`El::caret_style`](rune::El::caret_style)).
    pub fn caret_style(mut self, style: CaretStyle) -> Self {
        self.caret_style = Some(style);
        self
    }

    /// Overrides the text selection highlight colour, keeping the caret colour
    /// ([`El::selection_color`](rune::El::selection_color)). Defaults to [`Kit::selection`].
    pub fn selection_color(mut self, color: Color) -> Self {
        self.selection_color = Some(color);
        self
    }

    /// Active and inactive selection highlight and glyph ink
    /// ([`El::selection_style`](rune::El::selection_style)). Takes precedence over
    /// [`Self::selection_color`].
    pub fn selection_style(mut self, style: SelectionStyle) -> Self {
        self.selection_style = Some(style);
        self
    }

    /// Mark the inner editor as the control an enclosing [`El::modal`](rune::El::modal) (or
    /// popover under [`Cx::focus_into_popovers`](rune::Cx::focus_into_popovers)) focuses when it
    /// opens ([`El::autofocus`](rune::El::autofocus)).
    pub fn autofocus(mut self) -> Self {
        self.autofocus = true;
        self
    }

    crate::controls::state_setters!(
        visual_state;
        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        ;
        /// Disables the field, dimming it and stripping all input and assistive handlers.
    );

    delegate_number_field_setters!(@generic
        /// Binds this field to its [`NumberFieldState`] in the application state.
        pub fn on_edit<S: 'static>(f: impl for<'a> Fn(&'a mut S) -> &'a mut NumberFieldState + 'static);
        /// Fallible [`Self::on_edit`] ([`El::on_edit_opt`](rune::El::on_edit_opt)): returning `None`
        /// when the target [`NumberFieldState`] has gone away (for example a closed dialog or removed
        /// row) cleanly drops the event without mutating state.
        pub fn on_edit_opt<S: 'static>(f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut NumberFieldState> + 'static);
        /// Called whenever the accepted typed value changes (valid edits, clearing an optional field,
        /// stepping, commit clamping, or assistive `SetValue`).
        pub fn on_change<S: 'static>(f: impl Fn(&mut S, Option<f64>) + 'static);
        /// [`Self::on_change`] with access to [`Tx`].
        pub fn on_change_tx<S: 'static>(f: impl Fn(&mut S, Option<f64>, &mut Tx) + 'static);
        /// Called when the user commits a value via Enter, blur after editing, stepping, or assistive
        /// numeric `SetValue`.
        pub fn on_commit<S: 'static>(f: impl Fn(&mut S, Option<f64>) + 'static);
        /// [`Self::on_commit`] with access to [`Tx`].
        pub fn on_commit_tx<S: 'static>(f: impl Fn(&mut S, Option<f64>, &mut Tx) + 'static);
        /// Called during pointer scrubbing with the numeric value and [`ScrubPhase`]:
        /// [`ScrubPhase::Began`] once pointer travel crosses the click dead zone,
        /// [`ScrubPhase::Changed`] whenever the scrubbed value updates, and one terminal
        /// [`ScrubPhase::Ended`] (on release or lost release) or [`ScrubPhase::Cancelled`] (on Escape).
        ///
        /// When unset, scrubbing calls [`Self::on_change`] during the drag and [`Self::on_commit`]
        /// once on release.
        pub fn on_scrub<S: 'static>(f: impl Fn(&mut S, f64, ScrubPhase, &mut Tx) + 'static);
        /// Called whenever the authoritative committed canonical text changes (`None` when empty).
        pub fn on_change_text<S: 'static>(f: impl Fn(&mut S, Option<&str>) + 'static);
        /// [`Self::on_change_text`] with access to [`Tx`].
        pub fn on_change_text_tx<S: 'static>(f: impl Fn(&mut S, Option<&str>, &mut Tx) + 'static);
        /// Called when the user commits a value via Enter, blur after editing, stepping, or assistive
        /// `SetValue`, passing the authoritative committed canonical text (`None` when empty).
        pub fn on_commit_text<S: 'static>(f: impl Fn(&mut S, Option<&str>) + 'static);
        /// [`Self::on_commit_text`] with access to [`Tx`].
        pub fn on_commit_text_tx<S: 'static>(f: impl Fn(&mut S, Option<&str>, &mut Tx) + 'static);
        /// Called during pointer scrubbing with the authoritative canonical text (`None` when empty)
        /// and [`ScrubPhase`]. When neither `on_scrub` nor `on_scrub_text` is set, scrubbing falls
        /// back to `on_change` / `on_change_text` during the drag and `on_commit` / `on_commit_text`
        /// once on release.
        pub fn on_scrub_text<S: 'static>(f: impl Fn(&mut S, Option<&str>, ScrubPhase, &mut Tx) + 'static);
        /// Called with `true` when the editor gains in-window focus and `false` when it loses it.
        pub fn on_focus_change<S: 'static>(f: impl Fn(&mut S, bool, &mut Tx) + 'static);
        /// Intercepts keys on the focused inner editor (`El::on_input_key`).
        pub fn on_key<S: 'static>(f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static);
    );

    /// Builds the number field element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.visual_state == State::Disabled;
        let focused = self.inner.state().is_focused();
        let placeholder = self.inner.placeholder_text().unwrap_or("").to_owned();
        let wire = self.inner.disabled(disabled).wiring();

        let show_invalid = wire.is_invalid();
        let red = show_invalid && (k.invalid_text || self.plain);
        let ink = if red { c.danger.fg } else { c.text_base };
        let hint = if red { c.danger.fg } else { k.field_placeholder_color() };
        let style = self.style.unwrap_or(k.ty.ui_compact);
        let m = k.field_metrics();
        let base = if self.large { m.large_height } else { m.height };
        let height = self.height.map_or_else(|| base.max(style.line_px() + 12.0), |h| h.max(style.line_px()));

        let mut field = text_input(wire.display_edit(), style)
            .single_line()
            .key("input")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .color(ink)
            .rich_style(kit_rich_style(k))
            .placeholder(placeholder, hint)
            .caret(ink, k.selection())
            .description("");
        if let Some(color) = self.caret_color {
            field = field.caret_color(color);
        }
        if let Some(blink) = self.caret_blink {
            field = field.caret_blink(blink);
        }
        if let Some(style) = self.caret_style {
            field = field.caret_style(style);
        }
        if let Some(color) = self.selection_color {
            field = field.selection_color(color);
        }
        if let Some(sel_style) = self.selection_style {
            field = field.selection_style(sel_style);
        }
        if self.autofocus {
            field = field.autofocus();
        }
        field = wire.bind_input(field);

        let has_prefix = self.prefix.as_deref().is_some_and(|p| !p.is_empty());
        let scrub_active = wire.scrub_active();
        let whole_field_scrub = scrub_active && (self.scrub_whole_field || !has_prefix);
        let prefix_scrub = scrub_active && has_prefix;

        let mut value_row = row().key("value").grow(1.0).shrink().min_w(0.0).gap(6.0).center_y().clip_rounded(0.0);
        if let Some(prefix) = self.prefix.filter(|p| !p.is_empty()) {
            let mut prefix_el = el()
                .key("prefix")
                .pl(m.padding_x)
                .center()
                .child(text(prefix).font(style).color(c.text_muted))
                .a11y_hidden();
            if prefix_scrub {
                prefix_el = wire.bind_scrub(prefix_el.h_full());
            }
            value_row = value_row.child(prefix_el);
        } else {
            value_row = value_row.child(el().w((m.padding_x - 6.0).max(0.0)));
        }
        value_row = value_row.child(field);
        if whole_field_scrub && !focused {
            let cover =
                wire.bind_scrub(el().key("scrub").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).a11y_hidden());
            value_row = value_row.child(cover);
        }

        let pr = if self.stepper { 4.0 } else { m.padding_x };
        let mut box_el = row().role("textbox").h(height).pr(pr).gap(6.0).child(value_row);
        box_el = match crate::controls::sanitize_opt_width(self.width, Some(160.0)) {
            Some(w) => box_el.w(w),
            None => box_el.w_full(),
        };

        if let Some(suffix) = self.suffix.filter(|s| !s.is_empty()) {
            if whole_field_scrub && !focused {
                let suffix_el = wire.bind_scrub(
                    el().key("suffix")
                        .h_full()
                        .center()
                        .child(text(suffix).font(style).color(c.text_muted))
                        .a11y_hidden(),
                );
                box_el = box_el.child(suffix_el);
            } else {
                box_el = box_el
                    .child(text(suffix).key("suffix").font(style).color(c.text_muted).self_center().a11y_hidden());
            }
        }

        if self.stepper {
            let btn_side = (height - 8.0).clamp(k.text_size(18.0), k.text_size(24.0));
            let icon_side = (btn_side - 6.0).clamp(k.text_size(12.0), k.text_size(16.0));
            let dec = step_button(
                k,
                "decrement",
                "Decrement",
                &glyphs::MINUS,
                btn_side,
                icon_side,
                wire.decrement_disabled(),
                &wire,
                -1,
            );
            let inc = step_button(
                k,
                "increment",
                "Increment",
                &glyphs::PLUS,
                btn_side,
                icon_side,
                wire.increment_disabled(),
                &wire,
                1,
            );
            box_el = box_el.child(row().key("stepper").gap(2.0).self_center().center_y().child(dec).child(inc));
        }

        box_el = wire.bind_scrub_observer(box_el);

        field_shell(k, box_el, self.plain, self.visual_state, show_invalid, focused)
    }
}

#[allow(clippy::too_many_arguments)]
fn step_button(
    k: &Kit,
    key: &'static str,
    label: &'static str,
    glyph: &'static Icon,
    side: f32,
    icon_side: f32,
    disabled: bool,
    wire: &NumberFieldWiring,
    delta: i32,
) -> El {
    let c = &k.c;
    let color = if disabled { c.icon_faint } else { c.icon_muted };
    let mut b = row().key(key).size(side, side).center().radius(k.radius.sm).child(icon(glyph, icon_side).color(color));
    if !disabled {
        b = k.interactive(b.hit());
    }
    wire.bind_stepper(b, label, delta, disabled)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "draft_tests.rs"]
mod draft_tests;

#[cfg(test)]
#[path = "scrub_tests.rs"]
mod scrub_tests;

#[cfg(test)]
#[path = "codec_tests.rs"]
mod codec_tests;

#[cfg(test)]
#[path = "controlled_tests.rs"]
mod controlled_tests;

#[cfg(test)]
#[path = "locale_tests.rs"]
mod locale_tests;
