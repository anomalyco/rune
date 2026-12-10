//! Editable numeric input (`role="spinbutton"`) with integer and decimal entry, optional
//! bounds, step and page-step increments, empty optional values distinct from zero, editable
//! intermediate text (such as `-` or `1.`), optional prefix/suffix labels, and optional
//! increment/decrement buttons.
//!
//! Parsing, formatting, clamping, draft/scrub state machines, and WAI-ARIA/handler wiring are
//! delegated to [`crate::headless::NumberField`] as the single source of truth.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{
    BoolHandler, CaretStyle, Color, El, Icon, KeyEvent, KeyHandler, SelectionStyle, TextStyle, Tx,
    el, icon, row, text, text_input,
};

use crate::controls::text_input::{field_shell, kit_rich_style, name_field};
use crate::controls::time_field::field_look_setters;
use crate::headless::number_field::{
    DEFAULT_SCRUB_RATE, NumberFieldLens, NumberFieldScrubHandler, NumberFieldValueHandler,
    NumberFieldWiring,
};
pub use crate::headless::{
    CodecDraft, FixedDecimalCodec, Int64Codec, NumberFieldCodec, NumberFieldScrubTextHandler,
    NumberFieldState, NumberFieldTextHandler, ScrubPhase, Uint64Codec,
};
use crate::{Kit, State, glyphs, headless};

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
/// # use rune_kit::{Kit, NumberField, NumberFieldState};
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
    state: NumberFieldState,
    min: Option<f64>,
    max: Option<f64>,
    step: f64,
    page_step: Option<f64>,
    decimals: Option<u8>,
    fixed_decimals: bool,
    allow_empty: bool,
    decimal_separator: char,
    alternate_decimal_separator: Option<char>,
    controlled: Option<ControlledInput>,
    label: Option<String>,
    description: Option<String>,
    placeholder: String,
    prefix: Option<String>,
    suffix: Option<String>,
    stepper: bool,
    scrub: bool,
    scrub_whole_field: bool,
    scrub_rate: f32,
    large: bool,
    style: Option<TextStyle>,
    height: Option<f32>,
    width: Option<f32>,
    plain: bool,
    invalid: bool,
    read_only: bool,
    autofocus: bool,
    select_all_on_focus: bool,
    caret_color: Option<Color>,
    caret_blink: Option<bool>,
    caret_style: Option<CaretStyle>,
    selection_color: Option<Color>,
    selection_style: Option<SelectionStyle>,
    visual_state: State,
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
    /// Creates a number field displaying `state`. Defaults to unbounded decimals, `step = 1.0`,
    /// `allow_empty(true)`, width `Some(160.0)`, and no stepper buttons.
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
            decimal_separator: '.',
            alternate_decimal_separator: None,
            controlled: None,
            label: None,
            description: None,
            placeholder: String::new(),
            prefix: None,
            suffix: None,
            stepper: false,
            scrub: false,
            scrub_whole_field: false,
            scrub_rate: DEFAULT_SCRUB_RATE,
            large: false,
            style: None,
            height: None,
            width: Some(160.0),
            plain: false,
            invalid: false,
            read_only: false,
            autofocus: false,
            select_all_on_focus: false,
            caret_color: None,
            caret_blink: None,
            caret_style: None,
            selection_color: None,
            selection_style: None,
            visual_state: State::Rest,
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

    /// Installs a non-generic [`NumberFieldCodec`] for exact (non-`f64`) values. Takes precedence
    /// over `min`, `max`, `step`, `page_step`, `decimals`, `fixed_decimals`, `allow_empty`,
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

    /// Sets the inclusive minimum value. Values below `min` stay editable while typing and clamp on
    /// commit (Enter or blur) and stepping.
    pub fn min(mut self, min: f64) -> Self {
        self.min = Some(min);
        self
    }

    /// Sets the inclusive maximum value. Values above `max` stay editable while typing and clamp on
    /// commit (Enter or blur) and stepping.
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

    /// Sets the increment used by `Up`/`Down`, stepper buttons, and assistive `Increment`/`Decrement`
    /// (default `1.0`). Non-finite or non-positive values fall back to `1.0`.
    pub fn step(mut self, step: f64) -> Self {
        self.step = step;
        self
    }

    /// Sets the increment used by `PageUp`/`PageDown` (defaults to `step * 10.0`).
    pub fn page_step(mut self, step: f64) -> Self {
        self.page_step = Some(step);
        self
    }

    /// Sets the maximum fractional decimal places (0 for whole numbers). Excess fractional digits
    /// stay editable while typing and round on commit or stepping.
    pub fn decimals(mut self, decimals: u8) -> Self {
        self.decimals = Some(decimals);
        self
    }

    /// Restricts the field to whole numbers (shorthand for `.decimals(0)`).
    pub fn integer(self) -> Self {
        self.decimals(0)
    }

    /// When `true` and [`Self::decimals`] is set, pads trailing zeros on commit and stepping
    /// (for example `1.5` becomes `"1.50"` with `.decimals(2)`). Default `false`.
    pub fn fixed_decimals(mut self, fixed: bool) -> Self {
        self.fixed_decimals = fixed;
        self
    }

    /// Whether clearing the field produces `None` (default `true`, distinct from `Some(0.0)`).
    /// When `false`, committing an empty field restores the last accepted value.
    pub fn allow_empty(mut self, allow: bool) -> Self {
        self.allow_empty = allow;
        self
    }

    /// Sets the decimal separator character used when formatting, stepping, scrubbing, and
    /// committing, while accepting either the configured separator or `'.'` (at most one total)
    /// during draft and commit parsing. Default `'.'`.
    ///
    /// ASCII digits, signs (`'+'`, `'-'`), whitespace, and control characters fall back to `'.'`.
    pub fn decimal_separator(mut self, sep: char) -> Self {
        self.decimal_separator = sep;
        self
    }

    /// Sets an alternate decimal separator accepted during draft and commit parsing alongside
    /// [`Self::decimal_separator`] and `'.'`, without changing formatted output (for example,
    /// accepting `','` from European/Turkish numpads while keeping canonical `'.'` formatting).
    pub fn alternate_decimal_separator(mut self, sep: char) -> Self {
        self.alternate_decimal_separator = Some(sep);
        self
    }

    /// Binds a canonical external numeric value over the app-owned [`NumberFieldState`]: renders
    /// `value` while unfocused and not scrubbing, and lazily syncs state before focus, edit, step,
    /// scrub, or assistive updates without overwriting active drafts.
    pub fn controlled_value(mut self, value: Option<f64>) -> Self {
        self.controlled = Some(ControlledInput::Value(value));
        self
    }

    /// Binds canonical external text verbatim over the app-owned [`NumberFieldState`]: renders
    /// `text` while unfocused and not scrubbing, and lazily syncs state before focus, edit, step,
    /// scrub, or assistive updates without overwriting active drafts.
    pub fn controlled_text(mut self, text: Option<&str>) -> Self {
        self.controlled = Some(ControlledInput::Text(text.map(str::to_owned)));
        self
    }

    /// Placeholder text shown when the field is empty.
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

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

    /// Enables sideways pointer scrubbing (default `false`).
    ///
    /// When a non-empty [`Self::prefix`] is set, dragging the prefix sideways adjusts the value
    /// (both focused and unfocused). When no prefix is set, dragging anywhere on the unfocused
    /// field scrubs while clicking without movement focuses the editor for typing and selection.
    pub fn scrub(mut self, enabled: bool) -> Self {
        self.scrub = enabled;
        self
    }

    /// Allows dragging anywhere on the unfocused field to scrub (Blender / egui `DragValue`
    /// style), even when [`Self::prefix`] is also set. Clicking without movement focuses the
    /// field for typing and mouse drag-selection; once focused, dragging inside the digits
    /// selects text while any prefix handle still scrubs.
    pub fn scrub_whole_field(mut self, whole: bool) -> Self {
        self.scrub_whole_field = whole;
        if whole {
            self.scrub = true;
        }
        self
    }

    /// Horizontal pointer travel in window points per `step` while scrubbing (default `4.0`).
    /// Non-finite or non-positive values fall back to `4.0`.
    pub fn scrub_rate(mut self, points_per_step: f32) -> Self {
        self.scrub_rate = points_per_step;
        self
    }

    field_look_setters!(label, description, large, text_style, height, width, plain, invalid, read_only);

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

    /// Select all text when focused via keyboard (`Tab`), `autofocus`, or programmatic focus,
    /// leaving pointer clicks to place the caret where clicked
    /// ([`El::select_all_on_focus`](rune::El::select_all_on_focus)). Off by default (`false`).
    pub fn select_all_on_focus(mut self, on: bool) -> Self {
        self.select_all_on_focus = on;
        self
    }

    crate::controls::state_setters!(
        visual_state;
        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        ;
        /// Disables the field, dimming it and stripping all input and assistive handlers.
    );

    /// Binds this field to its [`NumberFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut NumberFieldState + 'static,
    ) -> Self {
        self.lens = Some(NumberFieldLens::new(f));
        self
    }

    pub(crate) fn on_edit_lens(mut self, lens: NumberFieldLens) -> Self {
        self.lens = Some(lens);
        self
    }

    pub(crate) fn on_change_handler(mut self, handler: NumberFieldValueHandler) -> Self {
        self.on_change = Some(handler);
        self
    }

    pub(crate) fn on_commit_handler(mut self, handler: NumberFieldValueHandler) -> Self {
        self.on_commit = Some(handler);
        self
    }

    /// Called whenever the accepted typed value changes (valid edits, clearing an optional field,
    /// stepping, commit clamping, or assistive `SetValue`).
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

    /// Called during pointer scrubbing with the numeric value and [`ScrubPhase`]:
    /// [`ScrubPhase::Began`] once pointer travel crosses the click dead zone,
    /// [`ScrubPhase::Changed`] whenever the scrubbed value updates, and one terminal
    /// [`ScrubPhase::Ended`] (on release or lost release) or [`ScrubPhase::Cancelled`] (on Escape).
    ///
    /// When unset, scrubbing calls [`Self::on_change`] during the drag and [`Self::on_commit`]
    /// once on release.
    pub fn on_scrub<S: 'static>(
        mut self,
        f: impl Fn(&mut S, f64, ScrubPhase, &mut Tx) + 'static,
    ) -> Self {
        self.on_scrub = Some(NumberFieldScrubHandler::new(f));
        self
    }

    /// Called whenever the authoritative committed canonical text changes (`None` when empty).
    pub fn on_change_text<S: 'static>(self, f: impl Fn(&mut S, Option<&str>) + 'static) -> Self {
        self.on_change_text_tx(move |s: &mut S, t, _| f(s, t))
    }

    /// [`Self::on_change_text`] with access to [`Tx`].
    pub fn on_change_text_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<&str>, &mut Tx) + 'static,
    ) -> Self {
        self.on_change_text = Some(NumberFieldTextHandler::new(f));
        self
    }

    /// Called when the user commits a value via Enter, blur after editing, stepping, or assistive
    /// `SetValue`, passing the authoritative committed canonical text (`None` when empty).
    pub fn on_commit_text<S: 'static>(self, f: impl Fn(&mut S, Option<&str>) + 'static) -> Self {
        self.on_commit_text_tx(move |s: &mut S, t, _| f(s, t))
    }

    /// [`Self::on_commit_text`] with access to [`Tx`].
    pub fn on_commit_text_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<&str>, &mut Tx) + 'static,
    ) -> Self {
        self.on_commit_text = Some(NumberFieldTextHandler::new(f));
        self
    }

    /// Called during pointer scrubbing with the authoritative canonical text (`None` when empty)
    /// and [`ScrubPhase`]. When neither `on_scrub` nor `on_scrub_text` is set, scrubbing falls
    /// back to `on_change` / `on_change_text` during the drag and `on_commit` / `on_commit_text`
    /// once on release.
    pub fn on_scrub_text<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<&str>, ScrubPhase, &mut Tx) + 'static,
    ) -> Self {
        self.on_scrub_text = Some(NumberFieldScrubTextHandler::new(f));
        self
    }

    /// Called with `true` when the editor gains in-window focus and `false` when it loses it.
    pub fn on_focus_change<S: 'static>(
        mut self,
        f: impl Fn(&mut S, bool, &mut Tx) + 'static,
    ) -> Self {
        self.on_focus_change = Some(BoolHandler::new(f));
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

    /// Builds the number field element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.visual_state == State::Disabled;
        let mut h = headless::NumberField::new(&self.state)
            .step(self.step)
            .fixed_decimals(self.fixed_decimals)
            .allow_empty(self.allow_empty)
            .decimal_separator(self.decimal_separator)
            .select_all_on_focus(self.select_all_on_focus)
            .invalid(self.invalid)
            .read_only(self.read_only)
            .disabled(disabled)
            .scrub(self.scrub)
            .scrub_rate(self.scrub_rate);
        if let Some(min) = self.min {
            h = h.min(min);
        }
        if let Some(max) = self.max {
            h = h.max(max);
        }
        if let Some(ps) = self.page_step {
            h = h.page_step(ps);
        }
        if let Some(d) = self.decimals {
            h = h.decimals(d);
        }
        if let Some(alt) = self.alternate_decimal_separator {
            h = h.alternate_decimal_separator(alt);
        }
        match &self.controlled {
            Some(ControlledInput::Value(v)) => h = h.controlled_value(*v),
            Some(ControlledInput::Text(t)) => h = h.controlled_text(t.as_deref()),
            None => {}
        }
        if let Some(codec) = self.codec {
            h = h.codec_shared(codec);
        }
        if let Some(lens) = self.lens {
            h = h.on_edit_lens(lens);
        }
        if let Some(cb) = self.on_change {
            h = h.on_change_handler(cb);
        }
        if let Some(cb) = self.on_change_text {
            h = h.on_change_text_handler(cb);
        }
        if let Some(cb) = self.on_commit {
            h = h.on_commit_handler(cb);
        }
        if let Some(cb) = self.on_commit_text {
            h = h.on_commit_text_handler(cb);
        }
        if let Some(cb) = self.on_scrub {
            h = h.on_scrub_handler(cb);
        }
        if let Some(cb) = self.on_scrub_text {
            h = h.on_scrub_text_handler(cb);
        }
        if let Some(cb) = self.on_focus_change {
            h = h.on_focus_change_handler(cb);
        }
        if let Some(cb) = self.on_key {
            h = h.on_key_handler(cb);
        }
        let wire = h.wiring();

        let show_invalid = wire.is_invalid();
        let red = show_invalid && (k.invalid_text || self.plain);
        let ink = if red { c.danger.fg } else { c.text_base };
        let hint = if red { c.danger.fg } else { k.field_placeholder_color() };
        let style = self.style.unwrap_or(k.ty.ui_compact);
        let m = k.field_metrics();
        let base = if self.large { m.large_height } else { m.height };
        let height = self
            .height
            .map_or_else(|| base.max(style.line_px() + 12.0), |h| h.max(style.line_px()));

        let mut field = text_input(wire.display_edit(), style)
            .single_line()
            .key("input")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .color(ink)
            .rich_style(kit_rich_style(k))
            .placeholder(self.placeholder.clone(), hint)
            .caret(ink, k.selection());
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
        field = name_field(
            field,
            self.label.as_deref(),
            &self.placeholder,
            self.description.as_deref(),
            disabled,
        );
        field = wire.bind_input(field);

        let has_prefix = self.prefix.as_deref().is_some_and(|p| !p.is_empty());
        let scrub_active = wire.scrub_active();
        let whole_field_scrub = scrub_active && (self.scrub_whole_field || !has_prefix);
        let prefix_scrub = scrub_active && has_prefix;

        let mut value_row = row()
            .key("value")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(6.0)
            .center_y()
            .clip_rounded(0.0);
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
        if whole_field_scrub && !self.state.is_focused() {
            let cover = wire.bind_scrub(
                el().key("scrub")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .a11y_hidden(),
            );
            value_row = value_row.child(cover);
        }

        let pr = if self.stepper { 4.0 } else { m.padding_x };
        let mut box_el = row().role("textbox").h(height).pr(pr).gap(6.0).child(value_row);
        box_el = match self.width {
            Some(w) => box_el.w(w),
            None => box_el.w_full(),
        };

        if let Some(suffix) = self.suffix.filter(|s| !s.is_empty()) {
            if whole_field_scrub && !self.state.is_focused() {
                let suffix_el = wire.bind_scrub(
                    el().key("suffix")
                        .h_full()
                        .center()
                        .child(text(suffix).font(style).color(c.text_muted))
                        .a11y_hidden(),
                );
                box_el = box_el.child(suffix_el);
            } else {
                box_el = box_el.child(
                    text(suffix)
                        .key("suffix")
                        .font(style)
                        .color(c.text_muted)
                        .self_center()
                        .a11y_hidden(),
                );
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
            box_el = box_el.child(
                row().key("stepper").gap(2.0).self_center().center_y().child(dec).child(inc),
            );
        }

        box_el = wire.bind_scrub_observer(box_el);

        field_shell(k, box_el, self.plain, self.visual_state, show_invalid, self.state.is_focused())
    }
}

enum ControlledInput {
    Value(Option<f64>),
    Text(Option<String>),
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
    let mut b = row()
        .key(key)
        .size(side, side)
        .center()
        .radius(k.radius.sm)
        .child(icon(glyph, icon_side).color(color));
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
