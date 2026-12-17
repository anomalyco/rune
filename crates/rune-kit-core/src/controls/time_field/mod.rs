//! Segmented local time input ([`TimeField`]) and combined date-time input ([`DateTimeField`]).
//!
//! Powered by [`rune_headless::TimeField`] and [`rune_headless::DateTimeField`] as the single
//! source of truth for segment state machines, keyboard navigation, and WAI-ARIA `group` /
//! `spinbutton` semantics, styled with [`Kit::field_metrics`](crate::Kit).

mod date_time;
mod field_look;
pub(crate) use self::field_look::field_look_setters;
pub(crate) mod picker;
pub(crate) mod segment_ui;

use rune::{Color, El, TextStyle, row};
use rune_headless::DatePickerPopover;

use self::picker::{BindPopover, wrap_styled_picker_popover};
use self::segment_ui::{SegmentLook, field_colors_and_height, leading_icon, time_separator_el};
use crate::controls::text_input::field_shell;
use crate::{Kit, State, glyphs};

pub use date_time::DateTimeField;
pub use rune_headless::{
    DateFieldFormat, DateOrder, DateSep, DateTimeFieldState, DateTimeSegment, DateTimeValue,
    DateValue, HourCycle, ParseDateTimeError, TimeFieldState, TimeSegment, TimeValue, Weekday,
};

/// Shared `Kit` presentation and accessibility state for [`TimeField`], [`DateTimeField`], and
/// [`DateField`](crate::DateField).
pub(crate) struct SegmentedFieldChrome {
    pub(crate) label: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) large: bool,
    pub(crate) style: Option<TextStyle>,
    pub(crate) height: Option<f32>,
    pub(crate) width: Option<f32>,
    default_width: f32,
    pub(crate) plain: bool,
    pub(crate) invalid: bool,
    pub(crate) read_only: bool,
    pub(crate) visual_state: State,
}

/// Copyable outer-shell parameters extracted during [`SegmentedFieldChrome::prepare`].
#[derive(Clone, Copy)]
pub(crate) struct SegmentedFieldShell {
    plain: bool,
    visual_state: State,
    show_invalid: bool,
    full_width: bool,
}

impl SegmentedFieldShell {
    pub(crate) fn finish(self, k: &Kit, box_el: El, is_focused: bool) -> El {
        field_shell(k, box_el, self.plain, self.visual_state, self.show_invalid, is_focused)
    }

    pub(crate) fn finish_with_popover(
        self,
        k: &Kit,
        box_el: El,
        is_focused: bool,
        popover_spec: Option<DatePickerPopover>,
        bind_popover: Option<BindPopover>,
        layer: Option<&mut Vec<El>>,
    ) -> El {
        let field_el = self.finish(k, box_el, is_focused);
        if let (Some(layer), Some(spec)) = (layer, popover_spec) {
            return wrap_styled_picker_popover(k, field_el, spec, bind_popover, self.full_width, layer);
        }
        field_el
    }
}

/// Resolved visual tokens, container element, and shell parameters produced by
/// [`SegmentedFieldChrome::prepare`].
pub(crate) struct PreparedSegmentedField {
    pub(crate) disabled: bool,
    pub(crate) style: TextStyle,
    pub(crate) height: f32,
    pub(crate) look: SegmentLook,
    pub(crate) sep_color: Color,
    pub(crate) container: El,
    pub(crate) invalid: bool,
    pub(crate) read_only: bool,
    pub(crate) label: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) shell: SegmentedFieldShell,
}

impl SegmentedFieldChrome {
    pub(crate) fn new(default_width: f32) -> Self {
        Self {
            label: None,
            description: None,
            large: false,
            style: None,
            height: None,
            width: Some(default_width),
            default_width,
            plain: false,
            invalid: false,
            read_only: false,
            visual_state: State::Rest,
        }
    }

    pub(crate) fn prepare(self, k: &Kit, state_invalid: bool, has_picker: bool) -> PreparedSegmentedField {
        let disabled = self.visual_state == State::Disabled;
        let show_invalid = (self.invalid || state_invalid) && !disabled;
        let (style, height, ink, hint) = field_colors_and_height(
            k,
            self.large,
            self.style,
            self.height,
            self.plain,
            self.visual_state,
            show_invalid,
        );
        let m = k.field_metrics();
        let pr = if has_picker { 4.0 } else { m.padding_x };
        let mut container = row().h(height).pl(m.padding_x).pr(pr).gap(6.0).center_y();
        let resolved_w = crate::controls::sanitize_opt_width(self.width, Some(self.default_width));
        container = match resolved_w {
            Some(w) => container.w(w),
            None => container.w_full(),
        };
        PreparedSegmentedField {
            disabled,
            style,
            height,
            look: SegmentLook::new(k, style, ink, hint),
            sep_color: if disabled { k.c.text_faint } else { k.c.text_muted },
            container,
            invalid: self.invalid,
            read_only: self.read_only,
            label: self.label,
            description: self.description,
            shell: SegmentedFieldShell {
                plain: self.plain,
                visual_state: self.visual_state,
                show_invalid,
                full_width: resolved_w.is_none(),
            },
        }
    }
}

/// Builds the inner `"segments"` row container shared by segmented date/time fields.
pub(crate) fn segments_row(grow: bool) -> El {
    let r = row().key("segments");
    let r = if grow { r.grow(1.0).shrink().min_w(0.0) } else { r };
    r.center_y().gap(1.0)
}

/// Generates shared presentation, bounds, callback, time-cycle, and calendar-picker builder
/// setters across [`TimeField`], [`DateTimeField`], and [`DateField`](crate::DateField).
macro_rules! impl_segmented_field_builders {
    (common: $ValueTy:ty) => {
        /// Sets an explicit key prefix for this field and its inner segments.
        pub fn key(mut self, key: impl Into<String>) -> Self {
            self.inner = self.inner.key(key);
            self
        }

        /// Sets the inclusive minimum valid value.
        pub fn min(mut self, min: $ValueTy) -> Self {
            self.inner = self.inner.min(min);
            self
        }

        /// Sets the inclusive maximum valid value.
        pub fn max(mut self, max: $ValueTy) -> Self {
            self.inner = self.inner.max(max);
            self
        }

        /// Sets both inclusive minimum and maximum value bounds.
        pub fn range(mut self, range: std::ops::RangeInclusive<$ValueTy>) -> Self {
            self.inner = self.inner.range(range);
            self
        }

        /// Whether clearing a segment produces `None` (default `true`).
        pub fn allow_empty(mut self, allow: bool) -> Self {
            self.inner = self.inner.allow_empty(allow);
            self
        }

        /// Accessible name for the control (not drawn; wrap in [`crate::Field`] for a visible
        /// label).
        pub fn label(mut self, label: impl Into<String>) -> Self {
            self.chrome.label = Some(label.into());
            self
        }

        /// Supplies localized accessible labels and placeholder text for segments and the calendar
        /// popover.
        pub fn labels(mut self, labels: crate::DateLabels) -> Self {
            self.inner = self.inner.labels(labels);
            self
        }

        /// Accessible description for the control (not drawn).
        pub fn description(mut self, description: impl Into<String>) -> Self {
            self.chrome.description = Some(description.into());
            self
        }

        /// Uses the large field height (`FieldMetrics::large_height`, 32 pt by default).
        pub fn large(mut self) -> Self {
            self.chrome.large = true;
            self
        }

        /// Overrides the control's text style (defaults to `k.ty.ui_compact`).
        pub fn text_style(mut self, style: rune::TextStyle) -> Self {
            self.chrome.style = Some(style);
            self
        }

        /// Overrides the box height in points (clamped to at least one point).
        pub fn height(mut self, points: f32) -> Self {
            self.chrome.height = crate::controls::finite_pos(points);
            self
        }

        /// Width in points; pass `None` to fill the parent (such as a [`crate::Field`]).
        pub fn width(mut self, width: Option<f32>) -> Self {
            self.chrome.width = width;
            self
        }

        /// Borderless appearance with no fill, shadow, hover tint, or focus outline.
        pub fn plain(mut self) -> Self {
            self.chrome.plain = true;
            self
        }

        /// Marks the field invalid in addition to internal validation.
        pub fn invalid(mut self, invalid: bool) -> Self {
            self.chrome.invalid = invalid;
            self
        }

        /// Keeps focus, caret, and navigation while refusing edits, stepping, and clearing.
        pub fn read_only(mut self, read_only: bool) -> Self {
            self.chrome.read_only = read_only;
            self
        }

        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        pub fn state(mut self, state: crate::State) -> Self {
            self.chrome.visual_state = state;
            self
        }

        /// Disables the field, dimming it and stripping all input and assistive handlers.
        pub fn disabled(mut self, disabled: bool) -> Self {
            if disabled {
                self.chrome.visual_state = crate::State::Disabled;
            }
            self
        }

        /// Called whenever the accepted value changes.
        pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, Option<$ValueTy>) + 'static) -> Self {
            self.inner = self.inner.on_change(f);
            self
        }

        /// [`Self::on_change`] with access to [`rune::Tx`].
        pub fn on_change_tx<S: 'static>(
            mut self,
            f: impl Fn(&mut S, Option<$ValueTy>, &mut rune::Tx) + 'static,
        ) -> Self {
            self.inner = self.inner.on_change_tx(f);
            self
        }

        /// Called when the user commits a value via Enter, blur, stepping, or assistive `SetValue`.
        pub fn on_commit<S: 'static>(mut self, f: impl Fn(&mut S, Option<$ValueTy>) + 'static) -> Self {
            self.inner = self.inner.on_commit(f);
            self
        }

        /// [`Self::on_commit`] with access to [`rune::Tx`].
        pub fn on_commit_tx<S: 'static>(
            mut self,
            f: impl Fn(&mut S, Option<$ValueTy>, &mut rune::Tx) + 'static,
        ) -> Self {
            self.inner = self.inner.on_commit_tx(f);
            self
        }

        /// Called with the raw clipboard text when a paste into this field cannot be parsed or is
        /// rejected by a disabled-date constraint.
        pub fn on_paste_rejected<S: 'static>(
            mut self,
            f: impl Fn(&mut S, &str, &mut rune::Tx) + 'static,
        ) -> Self {
            self.inner = self.inner.on_paste_rejected(f);
            self
        }

        /// Installs a pre-erased [`rune_headless::StrHandler`] invoked when a paste is rejected.
        pub fn on_paste_rejected_handler(mut self, handler: rune_headless::StrHandler) -> Self {
            self.inner = self.inner.on_paste_rejected_handler(handler);
            self
        }

        /// Called with `true` when focus enters the field and `false` when focus leaves it.
        pub fn on_focus_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut rune::Tx) + 'static) -> Self {
            self.inner = self.inner.on_focus_change(f);
            self
        }

        /// Intercepts keys while any segment inside the field has focus ([`rune::El::on_key`]).
        pub fn on_key<S: 'static>(
            mut self,
            f: impl Fn(&mut S, &rune::KeyEvent, &mut rune::Tx) -> bool + 'static,
        ) -> Self {
            self.inner = self.inner.on_key(f);
            self
        }
    };
    (time) => {
        /// Sets the 12-hour or 24-hour display and entry cycle (overrides any `locale`). When
        /// unset and no recognized `locale` was provided, follows [`crate::Kit::hour_cycle`]
        /// (the window's [`rune::Cx::system_hour_cycle`] via [`crate::KitCx::kit`], or
        /// [`crate::HourCycle::H24`] on a standalone [`crate::Kit`]).
        pub fn hour_cycle(mut self, cycle: crate::HourCycle) -> Self {
            self.inner = self.inner.hour_cycle(cycle);
            self
        }

        /// Shorthand for selecting 12-hour (`true`) vs 24-hour (`false`) mode (overrides any
        /// `locale`).
        pub fn hour_12(mut self, use_12_hour: bool) -> Self {
            self.inner = self.inner.hour_12(use_12_hour);
            self
        }

        /// Shows or hides the seconds segment (`HH:MM:SS`). Default `false`.
        pub fn show_seconds(mut self, show: bool) -> Self {
            self.inner = self.inner.show_seconds(show);
            self
        }

        /// Sets the minute increment used by `Up`/`Down` stepping (clamped to `1..=59`, default `1`).
        pub fn minute_step(mut self, step: u8) -> Self {
            self.inner = self.inner.minute_step(step);
            self
        }

        /// Sets the second increment used by `Up`/`Down` stepping (clamped to `1..=59`, default `1`).
        pub fn second_step(mut self, step: u8) -> Self {
            self.inner = self.inner.second_step(step);
            self
        }
    };
    (date_picker: $StateTy:ty) => {
        /// Sets the date segment order (default [`crate::DateOrder::Ymd`]).
        pub fn date_order(mut self, order: crate::DateOrder) -> Self {
            self.inner = self.inner.date_order(order);
            self
        }

        /// Sets the complete date segment order, gap separators, trailing literal, and padding.
        pub fn format(mut self, format: crate::DateFieldFormat) -> Self {
            self.inner = self.inner.format(format);
            self
        }

        /// Sets both gap separators between date segments and clears any trailing literal.
        pub fn separator(mut self, sep: &str) -> Self {
            self.inner = self.inner.separator(sep);
            self
        }

        /// Sets both gap separators and an optional trailing literal after the third date segment.
        pub fn separators(mut self, separators: [&str; 2], trailing: &str) -> Self {
            self.inner = self.inner.separators(separators, trailing);
            self
        }

        /// Derives date formatting (order, separators, padding), calendar `first_day_of_week`,
        /// and (on `DateTimeField`) 12/24-hour clock cycle from a BCP 47 or POSIX locale tag.
        /// Explicit overrides take precedence regardless of call order.
        pub fn locale(mut self, locale: &str) -> Self {
            self.inner = self.inner.locale(locale);
            self
        }

        /// Highlights `date` as today in the calendar popover.
        pub fn today(mut self, date: crate::DateValue) -> Self {
            self.inner = self.inner.today(date);
            self
        }

        /// Sets the first weekday column in the calendar popover.
        pub fn first_day_of_week(mut self, day: crate::Weekday) -> Self {
            self.inner = self.inner.first_day_of_week(day);
            self
        }

        /// Marks dates matching `f` as disabled in the calendar popover and typed validation.
        pub fn is_date_disabled(mut self, f: impl Fn(crate::DateValue) -> bool + 'static) -> Self {
            self.inner = self.inner.is_date_disabled(f);
            self
        }

        /// Shows or hides the previous/next year buttons in the calendar popover header (default
        /// `true`).
        pub fn year_navigation(mut self, show: bool) -> Self {
            self.inner = self.inner.year_navigation(show);
            self
        }

        /// Placement of the calendar popover relative to the field (default
        /// [`crate::Placement::BottomStart`]).
        pub fn placement(mut self, placement: crate::Placement) -> Self {
            self.inner = self.inner.placement(placement);
            self
        }

        /// Shows or hides the decorative leading calendar icon (defaults to `true` when no
        /// trailing calendar button is shown, `false` when one is shown).
        pub fn leading_icon(mut self, show: bool) -> Self {
            self.leading_icon = Some(show);
            self
        }

        /// Binds this field to its state in the application state.
        pub fn on_edit<S: 'static>(mut self, f: impl for<'a> Fn(&'a mut S) -> &'a mut $StateTy + 'static) -> Self {
            self.inner = self.inner.on_edit(f);
            self.bind_popover = Some(crate::controls::time_field::picker::bind_popover_for::<S>());
            self
        }
    };
}
pub(crate) use impl_segmented_field_builders;

/// Segmented local time field (`role="group"` containing `role="spinbutton"` parts), styled with
/// [`Kit::field_metrics`](crate::Kit).
///
/// Supports 24-hour (`00:00`) and 12-hour (`12:00 AM`) modes, optional seconds, direct digit
/// typing with auto-advance and clamping, `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` stepping,
/// `Left`/`Right` and `Tab`/`Shift+Tab` segment navigation, optional `min`/`max` bounds, and
/// AccessKit `SpinButton` semantics.
///
/// Wrap in [`crate::Field`] and pass `.width(None)` for a visible form label and help text;
/// [`Self::label`] and [`Self::description`] are accessibility-only, matching [`crate::TextInput`]
/// and [`crate::NumberField`].
///
/// ```
/// # use rune_kit_core::{HourCycle, Kit, TimeField, TimeFieldState, TimeValue};
/// struct App { start: TimeFieldState }
/// # let s = App { start: TimeFieldState::new(TimeValue::hm(9, 30)) };
/// # let k = &Kit::neutral(true);
/// let el = TimeField::new(&s.start)
///     .label("Start time")
///     .hour_cycle(HourCycle::H12)
///     .on_edit(|s: &mut App| &mut s.start)
///     .build(k);
/// # let _ = el;
/// ```
pub struct TimeField {
    inner: rune_headless::TimeField,
    leading_icon: bool,
    chrome: SegmentedFieldChrome,
}

impl TimeField {
    /// Creates a time field displaying `state`. Defaults to [`Kit::hour_cycle`] (following
    /// [`rune::Cx::system_hour_cycle`] when built with [`crate::KitCx::kit`]), minute precision
    /// (`show_seconds(false)`), `allow_empty(true)`, and width `Some(140.0)`.
    pub fn new(state: &TimeFieldState) -> TimeField {
        TimeField {
            inner: rune_headless::TimeField::new(state),
            leading_icon: true,
            chrome: SegmentedFieldChrome::new(140.0),
        }
    }

    impl_segmented_field_builders!(common: TimeValue);
    impl_segmented_field_builders!(time);

    /// Derives the 12-hour vs. 24-hour clock cycle from a BCP 47 or POSIX locale tag (honoring
    /// `-u-hc-*`). Explicit [`Self::hour_cycle`] / [`Self::hour_12`] calls take precedence
    /// regardless of call order.
    pub fn locale(mut self, locale: &str) -> Self {
        self.inner = self.inner.locale(locale);
        self
    }

    /// Shows or hides the leading clock icon (default `true`).
    pub fn leading_icon(mut self, show: bool) -> Self {
        self.leading_icon = show;
        self
    }

    /// Binds this field to its [`TimeFieldState`] in the application state.
    pub fn on_edit<S: 'static>(mut self, f: impl for<'a> Fn(&'a mut S) -> &'a mut TimeFieldState + 'static) -> Self {
        self.inner = self.inner.on_edit(f);
        self
    }

    /// Builds the segmented time field element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let is_focused = self.inner.state_ref().is_focused();
        let state_invalid = self.inner.state_ref().is_invalid();
        let prep = self.chrome.prepare(k, state_invalid, false);
        let shell = prep.shell;
        let look = prep.look;
        let style = prep.style;
        let sep_color = prep.sep_color;

        let base = if self.inner.has_hour_cycle_override() {
            self.inner
        } else {
            self.inner.hour_cycle(k.hour_cycle())
        };
        let mut inner = base
            .invalid(prep.invalid)
            .read_only(prep.read_only)
            .disabled(prep.disabled)
            .container(prep.container)
            .segments_container(segments_row(false))
            .render_segment(move |seg| {
                let min_width = if seg.segment == TimeSegment::Period { 28.0 } else { 22.0 };
                look.render(seg, min_width)
            })
            .render_separator(move |kind| time_separator_el(kind, style, sep_color));

        if let Some(label) = prep.label {
            inner = inner.label(label);
        }
        if let Some(desc) = prep.description {
            inner = inner.description(desc);
        }
        if self.leading_icon {
            inner = inner.leading(leading_icon(k, &glyphs::CLOCK, 14.0));
        }

        shell.finish(k, inner.build(), is_focused)
    }
}

#[cfg(test)]
#[path = "time_tests.rs"]
mod tests;
