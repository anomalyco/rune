//! Combined segmented local date and time field ([`DateTimeField`]), backed by
//! [`rune_headless::DateTimeField`] and styled with [`Kit::field_metrics`](crate::Kit).

use std::ops::RangeInclusive;

use rune::{El, KeyEvent, TextStyle, Tx, row};
use rune_headless::{DateSegment, DateTimeSegment, TimeSegment};

use super::DateTimeFieldState;
use super::field_look_setters;
use super::picker::{BindPopover, bind_popover_for, style_picker_button, wrap_styled_picker_popover};
use super::segment_ui::{
    SegmentLook, field_colors_and_height, leading_icon, section_divider, separator_el,
    time_separator_el,
};
use crate::controls::text_input::field_shell;
use crate::{DateOrder, DateTimeValue, DateValue, HourCycle, Kit, Placement, State, Weekday, glyphs};

/// Combined segmented local date and time field (`role="group"` containing `role="spinbutton"`
/// date and time parts), styled with [`Kit::field_metrics`](crate::Kit).
///
/// Combines calendar date segments (`YYYY-MM-DD`, `MM/DD/YYYY`, or `DD/MM/YYYY`) and time
/// segments (`HH:MM`, optional `:SS`, optional `AM/PM`) in one cohesive control with seamless
/// `Left`/`Right` and `Tab` navigation across the date-time boundary. Attach
/// [`Self::on_date_picker_toggle`] to show a trailing calendar popover trigger button ready for a
/// calendar picker popover.
///
/// ```
/// # use rune_kit::{DateTimeField, DateTimeFieldState, DateTimeValue, DateValue, HourCycle, Kit, TimeValue};
/// struct App { due: DateTimeFieldState }
/// # let initial = DateTimeValue::new(DateValue::new(2026, 4, 15).unwrap(), TimeValue::hm(14, 30).unwrap());
/// # let s = App { due: DateTimeFieldState::new(Some(initial)) };
/// # let k = &Kit::neutral(true);
/// let el = DateTimeField::new(&s.due)
///     .label("Due date and time")
///     .hour_cycle(HourCycle::H12)
///     .on_edit(|s: &mut App| &mut s.due)
///     .build(k);
/// # let _ = el;
/// ```
pub struct DateTimeField {
    inner: rune_headless::DateTimeField,
    bind_popover: Option<BindPopover>,
    leading_icon: Option<bool>,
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

impl DateTimeField {
    /// Creates a combined date-time field displaying `state`. Defaults to [`DateOrder::Ymd`],
    /// [`HourCycle::H24`], minute precision, `allow_empty(true)`, and width `Some(260.0)`.
    pub fn new(state: &DateTimeFieldState) -> DateTimeField {
        DateTimeField {
            inner: rune_headless::DateTimeField::new(state),
            bind_popover: None,
            leading_icon: None,
            label: None,
            description: None,
            large: false,
            style: None,
            height: None,
            width: Some(260.0),
            plain: false,
            invalid: false,
            read_only: false,
            visual_state: State::Rest,
        }
    }

    /// Sets an explicit key prefix for this field and its inner segments (`"{key}-year"`,
    /// `"{key}-month"`, `"{key}-day"`, `"{key}-hour"`, `"{key}-minute"`, `"{key}-second"`,
    /// `"{key}-period"`, and `"{key}-picker"` for the optional calendar button).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.inner = self.inner.key(key);
        self
    }

    /// Sets the date segment order (default [`DateOrder::Ymd`]).
    pub fn date_order(mut self, order: DateOrder) -> Self {
        self.inner = self.inner.date_order(order);
        self
    }

    /// Sets the date segment order from a BCP 47 locale tag via [`DateOrder::from_locale`].
    pub fn locale(mut self, locale: &str) -> Self {
        self.inner = self.inner.locale(locale);
        self
    }

    /// Highlights `date` as today in [`Self::build_with_picker`]'s calendar popover.
    pub fn today(mut self, date: DateValue) -> Self {
        self.inner = self.inner.today(date);
        self
    }

    /// Sets the first weekday column in [`Self::build_with_picker`]'s calendar popover.
    pub fn first_day_of_week(mut self, day: Weekday) -> Self {
        self.inner = self.inner.first_day_of_week(day);
        self
    }

    /// Marks matching dates as disabled in [`Self::build_with_picker`]'s calendar popover.
    pub fn is_date_disabled(mut self, f: impl Fn(DateValue) -> bool + 'static) -> Self {
        self.inner = self.inner.is_date_disabled(f);
        self
    }

    /// Placement of [`Self::build_with_picker`]'s calendar popover (default [`Placement::BottomStart`]).
    pub fn placement(mut self, placement: Placement) -> Self {
        self.inner = self.inner.placement(placement);
        self
    }

    /// Sets the 12-hour or 24-hour time cycle (default [`HourCycle::H24`]).
    pub fn hour_cycle(mut self, cycle: HourCycle) -> Self {
        self.inner = self.inner.hour_cycle(cycle);
        self
    }

    /// Shorthand for selecting 12-hour (`true`) vs 24-hour (`false`) time mode.
    pub fn hour_12(mut self, use_12_hour: bool) -> Self {
        self.inner = self.inner.hour_12(use_12_hour);
        self
    }

    /// Shows or hides the seconds segment. Default `false`.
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

    /// Sets the inclusive minimum valid local date-time.
    pub fn min(mut self, min: DateTimeValue) -> Self {
        self.inner = self.inner.min(min);
        self
    }

    /// Sets the inclusive maximum valid local date-time.
    pub fn max(mut self, max: DateTimeValue) -> Self {
        self.inner = self.inner.max(max);
        self
    }

    /// Sets both inclusive minimum and maximum local date-time bounds.
    pub fn range(mut self, range: RangeInclusive<DateTimeValue>) -> Self {
        self.inner = self.inner.range(range);
        self
    }

    /// Whether clearing a segment produces `None` (default `true`).
    pub fn allow_empty(mut self, allow: bool) -> Self {
        self.inner = self.inner.allow_empty(allow);
        self
    }

    /// Shows or hides the decorative leading calendar icon (defaults to `true` when no trailing
    /// date-picker toggle button is attached, `false` when one is attached).
    pub fn leading_icon(mut self, show: bool) -> Self {
        self.leading_icon = Some(show);
        self
    }

    /// Reports whether an attached calendar popover is currently open (`aria-expanded`).
    pub fn date_picker_open(mut self, open: bool) -> Self {
        self.inner = self.inner.date_picker_open(open);
        self
    }

    /// Names the mounted calendar popover's key for `aria-controls` on the trigger button.
    pub fn date_picker_controls(mut self, key: impl Into<String>) -> Self {
        self.inner = self.inner.date_picker_controls(key);
        self
    }

    /// Displays a trailing calendar button (`role="button"`, `aria-haspopup="dialog"`) that calls
    /// `f` when pressed, ready to open a calendar popover anchored to this field.
    pub fn on_date_picker_toggle<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        self.inner = self.inner.on_date_picker_toggle(f);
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

    /// Binds this field to its [`DateTimeFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut DateTimeFieldState + 'static,
    ) -> Self {
        self.inner = self.inner.on_edit(f);
        self.bind_popover = Some(bind_popover_for::<S>());
        self
    }

    /// Called whenever the accepted [`DateTimeValue`] changes.
    pub fn on_change<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<DateTimeValue>) + 'static,
    ) -> Self {
        self.inner = self.inner.on_change(f);
        self
    }

    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<DateTimeValue>, &mut Tx) + 'static,
    ) -> Self {
        self.inner = self.inner.on_change_tx(f);
        self
    }

    /// Called when the user commits a value via Enter, blur, stepping, or assistive `SetValue`.
    pub fn on_commit<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<DateTimeValue>) + 'static,
    ) -> Self {
        self.inner = self.inner.on_commit(f);
        self
    }

    /// [`Self::on_commit`] with access to [`Tx`].
    pub fn on_commit_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<DateTimeValue>, &mut Tx) + 'static,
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

    /// Builds the combined date-time field element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        self.build_inner(k, None)
    }

    /// Builds the date-time field with a built-in [`crate::DatePicker`] calendar [`crate::Popover`]
    /// pushed into `layer` when open, updating the date while preserving entered time.
    pub fn build_with_picker(self, k: &Kit, layer: &mut Vec<El>) -> El {
        self.build_inner(k, Some(layer))
    }

    fn build_inner(self, k: &Kit, layer: Option<&mut Vec<El>>) -> El {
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
        let has_picker = layer.is_some() || self.inner.has_custom_picker_toggle();
        let show_leading = self.leading_icon.unwrap_or(!has_picker);
        let pr = if has_picker { 4.0 } else { m.padding_x };

        let mut container = row().h(height).pl(m.padding_x).pr(pr).gap(6.0).center_y();
        container = match self.width {
            Some(w) => container.w(w),
            None => container.w_full(),
        };

        let look = SegmentLook::new(k, style, ink, hint);
        let sep_color = if disabled { k.c.text_faint } else { k.c.text_muted };
        let kit_btn = k.clone();

        let mut inner = self
            .inner
            .invalid(self.invalid)
            .read_only(self.read_only)
            .disabled(disabled)
            .container(container)
            .segments_container(row().key("segments").grow(1.0).shrink().min_w(0.0).center_y().gap(1.0))
            .section_divider(section_divider(k))
            .render_segment(move |seg| {
                let min_width = match seg.segment {
                    DateTimeSegment::Date(DateSegment::Year) => 36.0,
                    DateTimeSegment::Time(TimeSegment::Period) => 28.0,
                    _ => 22.0,
                };
                look.render(seg, min_width)
            })
            .render_date_separator(move |glyph| separator_el(glyph, style, sep_color))
            .render_time_separator(move |kind| time_separator_el(kind, style, sep_color))
            .render_picker_button(move |btn| style_picker_button(&kit_btn, height, btn.disabled));

        if let Some(label) = self.label {
            inner = inner.label(label);
        }
        if let Some(desc) = self.description {
            inner = inner.description(desc);
        }
        if show_leading {
            inner = inner.leading(leading_icon(k, &glyphs::CALENDAR, 14.0));
        }

        let (box_el, popover_spec) = inner.build_parts(layer.is_some());
        let field_el = field_shell(k, box_el, self.plain, self.visual_state, show_invalid, is_focused);
        if let (Some(layer), Some(spec)) = (layer, popover_spec) {
            return wrap_styled_picker_popover(
                k,
                field_el,
                spec,
                self.bind_popover,
                self.width.is_none(),
                layer,
            );
        }
        field_el
    }
}

#[cfg(test)]
#[path = "date_time_tests.rs"]
mod tests;
