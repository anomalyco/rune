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

use std::ops::RangeInclusive;

use rune::{El, KeyEvent, TextStyle, Tx, row};
use rune_headless::TimeSegment;

use self::segment_ui::{
    SegmentLook, field_colors_and_height, leading_icon, time_separator_el,
};
use crate::controls::text_input::field_shell;
use crate::{Kit, State, glyphs};

pub use date_time::DateTimeField;
pub use rune_headless::{
    DateOrder, DateTimeFieldState, DateTimeValue, DateValue, HourCycle, ParseDateTimeError,
    TimeFieldState, TimeValue, Weekday,
};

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
/// # use rune_kit::{HourCycle, Kit, TimeField, TimeFieldState, TimeValue};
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
    label: Option<String>,
    description: Option<String>,
    large: bool,
    style: Option<TextStyle>,
    height: Option<f32>,
    width: Option<f32>,
    plain: bool,
    invalid: bool,
    read_only: bool,
    visual_state: State,
}

impl TimeField {
    /// Creates a time field displaying `state`. Defaults to [`HourCycle::H24`], minute precision
    /// (`show_seconds(false)`), `allow_empty(true)`, and width `Some(140.0)`.
    pub fn new(state: &TimeFieldState) -> TimeField {
        TimeField {
            inner: rune_headless::TimeField::new(state),
            leading_icon: true,
            label: None,
            description: None,
            large: false,
            style: None,
            height: None,
            width: Some(140.0),
            plain: false,
            invalid: false,
            read_only: false,
            visual_state: State::Rest,
        }
    }

    /// Sets an explicit key prefix for this field and its inner segments (`"{key}-hour"`,
    /// `"{key}-minute"`, `"{key}-second"`, `"{key}-period"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.inner = self.inner.key(key);
        self
    }

    /// Sets the 12-hour or 24-hour display and entry cycle (default [`HourCycle::H24`]).
    /// Switching cycles preserves the underlying [`TimeValue`].
    pub fn hour_cycle(mut self, cycle: HourCycle) -> Self {
        self.inner = self.inner.hour_cycle(cycle);
        self
    }

    /// Shorthand for selecting 12-hour (`true`) vs 24-hour (`false`) mode.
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

    /// Sets the inclusive minimum valid time.
    pub fn min(mut self, min: TimeValue) -> Self {
        self.inner = self.inner.min(min);
        self
    }

    /// Sets the inclusive maximum valid time.
    pub fn max(mut self, max: TimeValue) -> Self {
        self.inner = self.inner.max(max);
        self
    }

    /// Sets both inclusive minimum and maximum time bounds.
    pub fn range(mut self, range: RangeInclusive<TimeValue>) -> Self {
        self.inner = self.inner.range(range);
        self
    }

    /// Whether clearing a segment produces `None` (default `true`). When `false`, committing an
    /// incomplete field restores the last accepted time.
    pub fn allow_empty(mut self, allow: bool) -> Self {
        self.inner = self.inner.allow_empty(allow);
        self
    }

    /// Shows or hides the leading clock icon (default `true`).
    pub fn leading_icon(mut self, show: bool) -> Self {
        self.leading_icon = show;
        self
    }

    field_look_setters!(
        label,
        description,
        large,
        text_style,
        height,
        width,
        plain,
        invalid,
        read_only
    );

    crate::controls::state_setters!(
        visual_state;
        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        ;
        /// Disables the field, dimming it and stripping all input and assistive handlers.
    );

    /// Binds this field to its [`TimeFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut TimeFieldState + 'static,
    ) -> Self {
        self.inner = self.inner.on_edit(f);
        self
    }

    /// Called whenever the accepted [`TimeValue`] changes.
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, Option<TimeValue>) + 'static) -> Self {
        self.inner = self.inner.on_change(f);
        self
    }

    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<TimeValue>, &mut Tx) + 'static,
    ) -> Self {
        self.inner = self.inner.on_change_tx(f);
        self
    }

    /// Called when the user commits a value via Enter, blur, stepping, or assistive `SetValue`.
    pub fn on_commit<S: 'static>(mut self, f: impl Fn(&mut S, Option<TimeValue>) + 'static) -> Self {
        self.inner = self.inner.on_commit(f);
        self
    }

    /// [`Self::on_commit`] with access to [`Tx`].
    pub fn on_commit_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<TimeValue>, &mut Tx) + 'static,
    ) -> Self {
        self.inner = self.inner.on_commit_tx(f);
        self
    }

    /// Called with `true` when focus enters the field and `false` when focus leaves it.
    pub fn on_focus_change<S: 'static>(
        mut self,
        f: impl Fn(&mut S, bool, &mut Tx) + 'static,
    ) -> Self {
        self.inner = self.inner.on_focus_change(f);
        self
    }

    /// Intercepts keys while any segment inside the field has focus (`El::on_key`).
    pub fn on_key<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.inner = self.inner.on_key(f);
        self
    }

    /// Builds the segmented time field element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let disabled = self.visual_state == State::Disabled;
        let is_focused = self.inner.state_ref().is_focused();
        let show_invalid = (self.invalid || self.inner.state_ref().is_invalid()) && !disabled;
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
        let look = SegmentLook::new(k, style, ink, hint);
        let sep_color = if disabled { k.c.text_faint } else { k.c.text_muted };

        let mut container = row().h(height).px(m.padding_x).gap(6.0).center_y();
        container = match self.width {
            Some(w) => container.w(w),
            None => container.w_full(),
        };

        let mut inner = self
            .inner
            .invalid(self.invalid)
            .read_only(self.read_only)
            .disabled(disabled)
            .container(container)
            .segments_container(row().key("segments").center_y().gap(1.0))
            .render_segment(move |seg| {
                let min_width = if seg.segment == TimeSegment::Period { 28.0 } else { 22.0 };
                look.render(seg, min_width)
            })
            .render_separator(move |kind| time_separator_el(kind, style, sep_color));

        if let Some(label) = self.label {
            inner = inner.label(label);
        }
        if let Some(desc) = self.description {
            inner = inner.description(desc);
        }
        if self.leading_icon {
            inner = inner.leading(leading_icon(k, &glyphs::CLOCK, 14.0));
        }

        field_shell(k, inner.build(), self.plain, self.visual_state, show_invalid, is_focused)
    }
}

#[cfg(test)]
#[path = "time_tests.rs"]
mod tests;
