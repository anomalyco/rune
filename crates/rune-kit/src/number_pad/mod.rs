//! In-app numeric keypad ([`NumberPad`]) and numeric date/time entry helpers.
//!
//! Designed for short numeric input (PINs, verification codes, prices, durations, civil dates,
//! and times) where the platform soft keyboard should stay dismissed and the keypad lives directly
//! inside the themed layout.
//!
//! # Key properties
//! - **Focus preservation:** every key sets [`rune::El::preserve_focus_on_press`] so pointer and
//!   touch presses leave the active field focused and never raise the mobile soft keyboard.
//! - **Zero-commit hover and press feedback:** surface overlays and press-scale animation
//!   (`0.97` over `150 ms`, automatically disabled under Reduce Motion) run on Rune's paint track
//!   with zero view commits.
//! - **Flexible wiring:** use [`NumberPad::new`] with [`NumberPad::on_key`] for custom handling,
//!   [`NumberPad::focus_routed`] / [`NumberPad::for_date_field`] / [`NumberPad::for_time_field`] /
//!   [`NumberPad::for_date_time_field`] to forward keys via [`rune::Tx::send_key`],
//!   [`NumberPad::bind`] for `String` drafts with decimal deduplication and `max_len`, or
//!   [`NumberPad::bind_date`] / [`NumberPad::bind_time`] / [`NumberPad::bind_date_time`] for
//!   fixed-slot numeric date/time entry with automatic impossible-digit disabling.
//! - **Stateless by default, opt-in hold state:** tap-only pads hold no state; attach a
//!   [`NumberPadState`] via [`NumberPad::hold_state`] for deterministic Backspace long-press clear
//!   ([`BackspaceHold::Clear`], the default) or hold-to-repeat ([`BackspaceHold::Repeat`]).
//! - **Accessibility and contrast:** announces as a `"group"` with role description `"keypad"`,
//!   each key as a labelled `"button"` with decorative text/icons hidden, and uses opaque solid
//!   backings with 1 pt `border_strong` (or `text_base` under forced colours) borders under
//!   Increase Contrast.

mod date;
mod dispatch;
mod entry;
mod render;
mod segments;
mod state;
mod time;

use std::rc::Rc;

use rune::{El, Haptic, HapticOutcome, Icon, ImpactStrength, StateAccess, Tx, TxHandler};
use rune_headless::{
    DateFieldState, DateTimeFieldState, DateTimeValue, DateValue, HourCycle, TimeFieldState,
    TimeValue,
};

use crate::{ButtonVariant, ControlSize, Kit, State, nonblank};

pub use date::DatePadBuffer;
pub use entry::{
    NumericEntryConfig, PadEntryOutcome, PadKey, StringEditOutcome, apply_pad_key_to_string,
    key_event_to_pad_key, pad_key_to_key_event,
};
pub use segments::{date_disabled_digits, date_time_disabled_digits, time_disabled_digits};
pub use state::{
    BackspaceHold, DEFAULT_CLEAR_DELAY, DEFAULT_REPEAT_DELAY, DEFAULT_REPEAT_INTERVAL,
    NumberPadEffect, NumberPadEvent, NumberPadHoldConfig, NumberPadPhase, NumberPadState,
};
pub use time::{DateTimePadBuffer, TimePadBuffer};

use dispatch::{
    Binding, DateLens, DateTimeLens, DispatchConfig, KeyCallback, StringCallback, StringLens,
    TimeLens, TypedChangeCallback, TypedCompleteCallback, make_dispatcher,
};
use render::{
    ActionSpec, DEFAULT_GAP, DEFAULT_PRESS_SCALE, HoldLens, KeyLabels, RenderSpec, build_pad,
};

/// Visual surface style for [`NumberPad`] keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PadAppearance {
    /// Raised neutral digit keys (`bg_button_neutral` + neutral elevation) with subtly tinted
    /// utility keys (`layer_02`).
    #[default]
    Plain,
    /// Soft flat surface fills (`layer_02`) with a subtle hairline inset ring; suits glass or
    /// sheet backdrops.
    Tinted,
    /// Transparent rest surface showing hover/press overlays on interaction (banking-style).
    Minimal,
}

/// Where the optional [`PadKey::Action`] key is placed in the keypad layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PadActionPlacement {
    /// Bottom-left cell of the 3×4 grid when no utility key (`decimal`, `negative`, `clear_key`)
    /// occupies it; otherwise placed in a full-width row below the grid.
    #[default]
    Auto,
    /// Always occupy the bottom-left cell (any extra utility keys move to the row below).
    BottomLeft,
    /// Always occupy the bottom-right cell (moving Backspace to bottom-left when shown).
    BottomRight,
    /// Always render in the row below the 3×4 grid.
    BottomRow,
}

/// Haptic feedback tokens fired when enabled [`NumberPad`] keys are pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NumberPadHaptics {
    /// Haptic fired on a normal key tap (`Impact(Light)` by default).
    pub key: Option<Haptic>,
    /// Haptic fired when clearing via [`PadKey::Clear`] (`Impact(Medium)` by default).
    pub clear: Option<Haptic>,
    /// Haptic fired when a bound entry reaches completion (`Notify(Success)` by default).
    pub complete: Option<Haptic>,
}

impl Default for NumberPadHaptics {
    fn default() -> Self {
        Self {
            key: Some(Haptic::Impact(ImpactStrength::Light)),
            clear: Some(Haptic::Impact(ImpactStrength::Medium)),
            complete: Some(Haptic::Notify(HapticOutcome::Success)),
        }
    }
}

impl NumberPadHaptics {
    /// Disables all haptic feedback on the keypad.
    pub const fn none() -> Self {
        Self { key: None, clear: None, complete: None }
    }
}

/// In-app themed numeric keypad widget (`3×4` digit grid with optional utility and action keys).
///
/// ```
/// # use rune_kit::{Kit, NumberPad};
/// struct App { pin: String }
/// let s = App { pin: String::new() };
/// let k = Kit::neutral(true);
/// let _el = NumberPad::bind(&s.pin, |a: &mut App| &mut a.pin)
///     .max_len(4)
///     .build(&k);
/// ```
pub struct NumberPad {
    key: String,
    label: Option<String>,
    appearance: PadAppearance,
    size: ControlSize,
    key_height: Option<f32>,
    gap: f32,
    radius: Option<f32>,
    show_letters: bool,
    show_decimal: bool,
    decimal_separator: String,
    leading_zero_on_decimal: bool,
    show_negative: bool,
    show_clear: bool,
    show_backspace: bool,
    action: Option<ActionSpec>,
    max_len: Option<usize>,
    route_to_focus: bool,
    focusable_keys: bool,
    press_scale: f32,
    haptics: NumberPadHaptics,
    hold_config: NumberPadHoldConfig,
    hold_lens: Option<HoldLens>,
    state: State,
    disabled_mask: [bool; 10],
    disabled_fn: Option<Box<dyn Fn(PadKey) -> bool>>,
    key_states: Vec<(PadKey, State)>,
    labels: KeyLabels,
    binding: Option<Binding>,
    on_key: Option<KeyCallback>,
    on_submit: Option<TxHandler>,
    on_change: Option<StringCallback>,
    on_complete: Option<StringCallback>,
    on_date_change: Option<TypedChangeCallback<DateValue>>,
    on_date_complete: Option<TypedCompleteCallback<DateValue>>,
    on_time_change: Option<TypedChangeCallback<TimeValue>>,
    on_time_complete: Option<TypedCompleteCallback<TimeValue>>,
    on_date_time_change: Option<TypedChangeCallback<DateTimeValue>>,
    on_date_time_complete: Option<TypedCompleteCallback<DateTimeValue>>,
}

impl Default for NumberPad {
    fn default() -> Self {
        Self::new()
    }
}

impl NumberPad {
    /// Creates a stateless `3×4` numeric keypad (`1..=9`, `0`, `⌫`).
    pub fn new() -> Self {
        Self {
            key: "number-pad".to_owned(),
            label: None,
            appearance: PadAppearance::Plain,
            size: ControlSize::Large,
            key_height: None,
            gap: DEFAULT_GAP,
            radius: None,
            show_letters: false,
            show_decimal: false,
            decimal_separator: ".".to_owned(),
            leading_zero_on_decimal: false,
            show_negative: false,
            show_clear: false,
            show_backspace: true,
            action: None,
            max_len: None,
            route_to_focus: false,
            focusable_keys: false,
            press_scale: DEFAULT_PRESS_SCALE,
            haptics: NumberPadHaptics::default(),
            hold_config: NumberPadHoldConfig::default(),
            hold_lens: None,
            state: State::Rest,
            disabled_mask: [false; 10],
            disabled_fn: None,
            key_states: Vec::new(),
            labels: KeyLabels { decimal: None, sign: None, backspace: None, clear: None },
            binding: None,
            on_key: None,
            on_submit: None,
            on_change: None,
            on_complete: None,
            on_date_change: None,
            on_date_complete: None,
            on_time_change: None,
            on_time_complete: None,
            on_date_time_change: None,
            on_date_time_complete: None,
        }
    }

    /// Creates a focus-routed keypad that forwards each press to the focused control via
    /// [`Tx::send_key`] while leaving focus untouched.
    pub fn focus_routed() -> Self {
        Self::new().route_to_focus(true)
    }

    /// Creates a keypad bound directly to a `String` draft (PIN, code, or decimal amount).
    pub fn bind<S: 'static>(
        _value: &str,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut String + 'static,
    ) -> Self {
        let lens: StringLens = Rc::new(move |s: StateAccess<'_>| s.cast::<S>().map(&access));
        let mut pad = Self::new();
        pad.binding = Some(Binding::String(lens));
        pad
    }

    /// Creates a keypad bound directly to a [`DatePadBuffer`], automatically disabling impossible
    /// next digits for the current slot, leap years, and configured bounds.
    pub fn bind_date<S: 'static>(
        buf: &DatePadBuffer,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut DatePadBuffer + 'static,
    ) -> Self {
        let lens: DateLens = Rc::new(move |s: StateAccess<'_>| s.cast::<S>().map(&access));
        let mut pad = Self::new().disabled_digits(buf.disabled_digits());
        pad.binding = Some(Binding::Date(lens));
        pad
    }

    /// Creates a keypad bound directly to a [`TimePadBuffer`], automatically disabling impossible
    /// next digits for the configured [`HourCycle`] and bounds.
    pub fn bind_time<S: 'static>(
        buf: &TimePadBuffer,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut TimePadBuffer + 'static,
    ) -> Self {
        let lens: TimeLens = Rc::new(move |s: StateAccess<'_>| s.cast::<S>().map(&access));
        let mut pad = Self::new().disabled_digits(buf.disabled_digits());
        pad.binding = Some(Binding::Time(lens));
        pad
    }

    /// Creates a keypad bound directly to a [`DateTimePadBuffer`], flowing digits from date into
    /// time and stepping Backspace backwards across segments automatically.
    pub fn bind_date_time<S: 'static>(
        buf: &DateTimePadBuffer,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut DateTimePadBuffer + 'static,
    ) -> Self {
        let lens: DateTimeLens = Rc::new(move |s: StateAccess<'_>| s.cast::<S>().map(&access));
        let mut pad = Self::new().disabled_digits(buf.disabled_digits());
        pad.binding = Some(Binding::DateTime(lens));
        pad
    }

    /// Creates a focus-routed keypad whose disabled digits follow `state`'s active date segment
    /// and optional inclusive `min`/`max` bounds.
    pub fn for_date_field(
        state: &DateFieldState,
        min: Option<DateValue>,
        max: Option<DateValue>,
    ) -> Self {
        Self::focus_routed().disabled_digits(date_disabled_digits(state, min, max))
    }

    /// Creates a focus-routed keypad whose disabled digits follow `state`'s active time segment
    /// for `cycle` and optional inclusive `min`/`max` bounds.
    pub fn for_time_field(
        state: &TimeFieldState,
        cycle: HourCycle,
        min: Option<TimeValue>,
        max: Option<TimeValue>,
    ) -> Self {
        Self::focus_routed().disabled_digits(time_disabled_digits(state, cycle, min, max))
    }

    /// Creates a focus-routed keypad whose disabled digits follow `state`'s active date-time
    /// segment for `cycle` and optional inclusive `min`/`max` bounds.
    pub fn for_date_time_field(
        state: &DateTimeFieldState,
        cycle: HourCycle,
        min: Option<DateTimeValue>,
        max: Option<DateTimeValue>,
    ) -> Self {
        Self::focus_routed().disabled_digits(date_time_disabled_digits(state, cycle, min, max))
    }

    /// Sets the element key prefix (default `"number-pad"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        if let Some(k) = nonblank(key) {
            self.key = k;
        }
        self
    }

    /// Sets the accessible group label (default `"Number pad"`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Sets the visual surface style ([`PadAppearance::Plain`] by default).
    pub fn appearance(mut self, appearance: PadAppearance) -> Self {
        self.appearance = appearance;
        self
    }

    /// Sets the key height and typography preset ([`ControlSize::Large`] by default).
    pub fn size(mut self, size: ControlSize) -> Self {
        self.size = size;
        self
    }

    /// Overrides the key height in logical points (ignores non-finite or non-positive values).
    pub fn key_height(mut self, height: f32) -> Self {
        self.key_height = (height.is_finite() && height > 0.0).then_some(height);
        self
    }

    /// Sets the row and column gap between keys in logical points (default `8.0`).
    pub fn gap(mut self, gap: f32) -> Self {
        if gap.is_finite() && gap >= 0.0 {
            self.gap = gap;
        }
        self
    }

    /// Overrides the corner radius of each key in logical points.
    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = (radius.is_finite() && radius >= 0.0).then_some(radius);
        self
    }

    /// Shows or hides telephone letter subtitles (`"ABC"`..`"WXYZ"`) under `2..=9`.
    pub fn letters(mut self, show: bool) -> Self {
        self.show_letters = show;
        self
    }

    /// Shows or hides the decimal separator key (`false` by default).
    pub fn decimal(mut self, show: bool) -> Self {
        self.show_decimal = show;
        self
    }

    /// Sets the locale decimal separator string (`"."` by default; blank values are ignored).
    pub fn decimal_separator(mut self, sep: impl Into<String>) -> Self {
        if let Some(s) = nonblank(sep) {
            self.decimal_separator = s;
        }
        self
    }

    /// In string-bound mode, prepends `"0"` when [`PadKey::Decimal`] is pressed on `""` or `"-"`.
    pub fn leading_zero_on_decimal(mut self, on: bool) -> Self {
        self.leading_zero_on_decimal = on;
        self
    }

    /// Shows or hides the leading negative sign toggle key (`false` by default).
    pub fn negative(mut self, show: bool) -> Self {
        self.show_negative = show;
        self
    }

    /// Shows or hides a dedicated Clear (`"C"`) key (`false` by default).
    pub fn clear_key(mut self, show: bool) -> Self {
        self.show_clear = show;
        self
    }

    /// Shows or hides the Backspace (`⌫`) key (`true` by default).
    pub fn backspace(mut self, show: bool) -> Self {
        self.show_backspace = show;
        self
    }

    /// Adds an optional confirm / submit action key with an optional icon and label.
    pub fn action(mut self, icon: Option<&'static Icon>, label: impl Into<String>) -> Self {
        let label = label.into();
        let prev_variant = self.action.as_ref().and_then(|a| a.variant);
        let prev_placement =
            self.action.as_ref().map_or(PadActionPlacement::Auto, |a| a.placement);
        self.action = Some(ActionSpec {
            icon,
            label: if label.trim().is_empty() { "Done".to_owned() } else { label },
            variant: prev_variant,
            placement: prev_placement,
        });
        self
    }

    /// Overrides the [`ButtonVariant`] used for the [`PadKey::Action`] key.
    pub fn action_variant(mut self, variant: ButtonVariant) -> Self {
        if let Some(a) = &mut self.action {
            a.variant = Some(variant);
        }
        self
    }

    /// Controls where the [`PadKey::Action`] key sits in the grid.
    pub fn action_placement(mut self, placement: PadActionPlacement) -> Self {
        if let Some(a) = &mut self.action {
            a.placement = placement;
        }
        self
    }

    /// Sets the maximum character count for [`Self::bind`] string drafts.
    pub fn max_len(mut self, max_len: usize) -> Self {
        self.max_len = Some(max_len);
        self
    }

    /// Forwards key presses to the currently focused control via [`Tx::send_key`].
    pub fn route_to_focus(mut self, on: bool) -> Self {
        self.route_to_focus = on;
        self
    }

    /// Controls whether individual keys enter the keyboard Tab focus order (`false` by default).
    pub fn focusable_keys(mut self, on: bool) -> Self {
        self.focusable_keys = on;
        self
    }

    /// Sets the tactile scale-down factor while a key is pressed (default `0.97`; `1.0` disables).
    pub fn press_scale(mut self, scale: f32) -> Self {
        self.press_scale = scale;
        self
    }

    /// Enables or disables default haptic feedback on key presses (`true` by default).
    pub fn haptics(mut self, enabled: bool) -> Self {
        self.haptics = if enabled { NumberPadHaptics::default() } else { NumberPadHaptics::none() };
        self
    }

    /// Sets custom haptic tokens for taps, clear, and completion.
    pub fn haptics_config(mut self, haptics: NumberPadHaptics) -> Self {
        self.haptics = haptics;
        self
    }

    /// Selects the Backspace hold mode ([`BackspaceHold::Clear`] by default).
    pub fn backspace_hold(mut self, mode: BackspaceHold) -> Self {
        self.hold_config.mode = mode;
        self
    }

    /// Sets full Backspace hold timing configuration.
    pub fn hold_config(mut self, config: NumberPadHoldConfig) -> Self {
        self.hold_config = config;
        self
    }

    /// Binds an app-owned [`NumberPadState`] for timed Backspace long-press clear or repeat.
    pub fn hold_state<S: 'static>(
        mut self,
        _state: &NumberPadState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut NumberPadState + 'static,
    ) -> Self {
        self.hold_lens = Some(Rc::new(move |s: StateAccess<'_>| s.cast::<S>().map(&access)));
        self
    }

    /// Disables the entire keypad when `true`.
    pub fn disabled(mut self, disabled: bool) -> Self {
        if disabled {
            self.state = State::Disabled;
        } else if self.state == State::Disabled {
            self.state = State::Rest;
        }
        self
    }

    /// Forces a visual [`State`] across the keypad (for galleries and headless snapshots).
    pub fn state(mut self, state: State) -> Self {
        self.state = state;
        self
    }

    /// Forces a visual [`State`] on one specific [`PadKey`] (for headless snapshots).
    pub fn key_state(mut self, key: PadKey, state: State) -> Self {
        self.key_states.push((key, state));
        self
    }

    /// Merges a 10-element disabled-digit mask (`mask[d] == true` disables `PadKey::Digit(d)`).
    pub fn disabled_digits(mut self, mask: [bool; 10]) -> Self {
        for (dst, src) in self.disabled_mask.iter_mut().zip(mask) {
            *dst |= src;
        }
        self
    }

    /// Predicate disabling individual keys (for example greying out impossible next digits).
    pub fn disabled_keys(mut self, predicate: impl Fn(PadKey) -> bool + 'static) -> Self {
        self.disabled_fn = Some(Box::new(predicate));
        self
    }

    /// Overrides the AccessKit label for the Backspace key (default `"Delete"`).
    pub fn backspace_label(mut self, label: impl Into<String>) -> Self {
        self.labels.backspace = nonblank(label);
        self
    }

    /// Overrides the AccessKit label for the Clear key (default `"Clear"`).
    pub fn clear_label(mut self, label: impl Into<String>) -> Self {
        self.labels.clear = nonblank(label);
        self
    }

    /// Overrides the AccessKit label for the Decimal key.
    pub fn decimal_label(mut self, label: impl Into<String>) -> Self {
        self.labels.decimal = nonblank(label);
        self
    }

    /// Overrides the AccessKit label for the negative sign key (default `"Negative sign"`).
    pub fn sign_label(mut self, label: impl Into<String>) -> Self {
        self.labels.sign = nonblank(label);
        self
    }

    /// Registers a callback invoked whenever an enabled key is activated.
    pub fn on_key<S: 'static>(mut self, f: impl Fn(&mut S, PadKey, &mut Tx) + 'static) -> Self {
        self.on_key = Some(Rc::new(move |state: StateAccess<'_>, key, tx| {
            if let Some(s) = state.cast::<S>() {
                f(s, key, tx);
            }
        }));
        self
    }

    /// State-independent variant of [`Self::on_key`].
    pub fn on_key_any(mut self, f: impl Fn(PadKey, &mut Tx) + 'static) -> Self {
        self.on_key = Some(Rc::new(move |_, key, tx| f(key, tx)));
        self
    }

    /// Registers a callback invoked when the [`PadKey::Action`] key is activated.
    pub fn on_submit<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_submit = Some(TxHandler::new(f));
        self
    }

    /// Registers a callback invoked when a [`Self::bind`] string draft changes or clears.
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.on_change = Some(Rc::new(move |state: StateAccess<'_>, val, tx| {
            if let Some(s) = state.cast::<S>() {
                f(s, val, tx);
            }
        }));
        self
    }

    /// Registers a callback invoked when a [`Self::bind`] string draft reaches [`Self::max_len`].
    pub fn on_complete<S: 'static>(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.on_complete = Some(Rc::new(move |state: StateAccess<'_>, val, tx| {
            if let Some(s) = state.cast::<S>() {
                f(s, val, tx);
            }
        }));
        self
    }

    /// Registers a callback invoked when a [`Self::bind_date`] buffer changes or clears.
    pub fn on_date_change<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<DateValue>, &mut Tx) + 'static,
    ) -> Self {
        self.on_date_change = Some(Rc::new(move |state: StateAccess<'_>, val, tx| {
            if let Some(s) = state.cast::<S>() {
                f(s, val, tx);
            }
        }));
        self
    }

    /// Registers a callback invoked when a [`Self::bind_date`] buffer completes a valid date.
    pub fn on_date_complete<S: 'static>(
        mut self,
        f: impl Fn(&mut S, DateValue, &mut Tx) + 'static,
    ) -> Self {
        self.on_date_complete = Some(Rc::new(move |state: StateAccess<'_>, val, tx| {
            if let Some(s) = state.cast::<S>() {
                f(s, val, tx);
            }
        }));
        self
    }

    /// Registers a callback invoked when a [`Self::bind_time`] buffer changes or clears.
    pub fn on_time_change<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<TimeValue>, &mut Tx) + 'static,
    ) -> Self {
        self.on_time_change = Some(Rc::new(move |state: StateAccess<'_>, val, tx| {
            if let Some(s) = state.cast::<S>() {
                f(s, val, tx);
            }
        }));
        self
    }

    /// Registers a callback invoked when a [`Self::bind_time`] buffer completes a valid time.
    pub fn on_time_complete<S: 'static>(
        mut self,
        f: impl Fn(&mut S, TimeValue, &mut Tx) + 'static,
    ) -> Self {
        self.on_time_complete = Some(Rc::new(move |state: StateAccess<'_>, val, tx| {
            if let Some(s) = state.cast::<S>() {
                f(s, val, tx);
            }
        }));
        self
    }

    /// Registers a callback invoked when a [`Self::bind_date_time`] buffer changes or clears.
    pub fn on_date_time_change<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<DateTimeValue>, &mut Tx) + 'static,
    ) -> Self {
        self.on_date_time_change = Some(Rc::new(move |state: StateAccess<'_>, val, tx| {
            if let Some(s) = state.cast::<S>() {
                f(s, val, tx);
            }
        }));
        self
    }

    /// Registers a callback invoked when a [`Self::bind_date_time`] buffer completes a valid
    /// date-time.
    pub fn on_date_time_complete<S: 'static>(
        mut self,
        f: impl Fn(&mut S, DateTimeValue, &mut Tx) + 'static,
    ) -> Self {
        self.on_date_time_complete = Some(Rc::new(move |state: StateAccess<'_>, val, tx| {
            if let Some(s) = state.cast::<S>() {
                f(s, val, tx);
            }
        }));
        self
    }

    /// Builds the keypad [`El`] using `k`'s semantic tokens and text scale.
    pub fn build(self, k: &Kit) -> El {
        let sep = if self.decimal_separator.is_empty() {
            ".".to_owned()
        } else {
            self.decimal_separator
        };
        let entry_cfg = NumericEntryConfig {
            max_len: self.max_len,
            allow_decimal: self.show_decimal,
            decimal_separator: sep.clone(),
            leading_zero_on_decimal: self.leading_zero_on_decimal,
            allow_negative: self.show_negative,
        };
        let is_stateless_noop = self.binding.is_none()
            && !self.route_to_focus
            && self.on_key.is_none()
            && self.on_submit.is_none()
            && self.haptics == NumberPadHaptics::none();

        let dispatch = make_dispatcher(DispatchConfig {
            binding: self.binding,
            entry_cfg,
            decimal_separator: sep.clone(),
            route_to_focus: self.route_to_focus,
            haptics: self.haptics,
            on_key: self.on_key,
            on_submit: self.on_submit,
            on_change: self.on_change,
            on_complete: self.on_complete,
            on_date_change: self.on_date_change,
            on_date_complete: self.on_date_complete,
            on_time_change: self.on_time_change,
            on_time_complete: self.on_time_complete,
            on_date_time_change: self.on_date_time_change,
            on_date_time_complete: self.on_date_time_complete,
        });

        build_pad(
            RenderSpec {
                prefix: self.key,
                pad_label: self.label.unwrap_or_else(|| "Number pad".to_owned()),
                appearance: self.appearance,
                size: self.size,
                key_height: self.key_height,
                gap: self.gap,
                radius: self.radius,
                show_letters: self.show_letters,
                show_decimal: self.show_decimal,
                decimal_separator: sep,
                show_negative: self.show_negative,
                show_clear: self.show_clear,
                show_backspace: self.show_backspace,
                action: self.action,
                labels: self.labels,
                focusable_keys: self.focusable_keys,
                press_scale: self.press_scale,
                hold_config: self.hold_config,
                hold_lens: self.hold_lens,
                pad_state: self.state,
                disabled_mask: self.disabled_mask,
                disabled_fn: self.disabled_fn,
                key_states: self.key_states,
                dispatch,
                is_stateless_noop,
            },
            k,
        )
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;