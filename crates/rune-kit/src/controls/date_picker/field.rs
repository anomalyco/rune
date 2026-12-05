//! Segmented civil date input ([`DateField`]) with an attached [`DatePicker`](super::DatePicker)
//! [`Popover`](crate::Popover), backed by [`rune_headless::DateField`].

use std::ops::RangeInclusive;

use rune::{El, KeyEvent, TextStyle, Tx, row};
use rune_headless::DateSegment;

use crate::controls::text_input::field_shell;
use crate::controls::time_field::field_look_setters;
use crate::controls::time_field::picker::{
    BindPopover, bind_popover_for, style_picker_button, wrap_styled_picker_popover,
};
use crate::controls::time_field::segment_ui::{
    SegmentLook, field_colors_and_height, leading_icon, separator_el,
};
use crate::{DateFieldState, DateOrder, DateValue, Kit, Placement, State, Weekday, glyphs};

/// Segmented local civil date field (`role="group"` containing `role="spinbutton"` year, month,
/// and day parts) paired with a trailing calendar button that opens a
/// [`DatePicker`](super::DatePicker) inside a [`Popover`](crate::Popover).
///
/// Defaults to ISO `YYYY-MM-DD` ([`DateOrder::Ymd`]) to avoid `MM/DD` vs `DD/MM` ambiguity;
/// pass [`Self::date_order`] or [`Self::locale`] to switch formats.
///
/// ```
/// # use rune_kit::{DateField, DateFieldState, DateValue, Kit};
/// struct App { due: DateFieldState }
/// # let s = App { due: DateFieldState::new(DateValue::new(2026, 4, 15)) };
/// # let k = &Kit::neutral(true);
/// # let mut layer = Vec::new();
/// let el = DateField::new(&s.due)
///     .label("Due date")
///     .on_edit(|s: &mut App| &mut s.due)
///     .build(k, &mut layer);
/// # let _ = el;
/// ```
pub struct DateField {
    inner: rune_headless::DateField,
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

impl DateField {
    /// Creates a date field displaying `state`. Defaults to [`DateOrder::Ymd`] (`YYYY-MM-DD`),
    /// `allow_empty(true)`, `show_picker(true)`, `Placement::BottomStart`, and width `Some(164.0)`.
    pub fn new(state: &DateFieldState) -> DateField {
        DateField {
            inner: rune_headless::DateField::new(state),
            bind_popover: None,
            leading_icon: None,
            label: None,
            description: None,
            large: false,
            style: None,
            height: None,
            width: Some(164.0),
            plain: false,
            invalid: false,
            read_only: false,
            visual_state: State::Rest,
        }
    }

    /// Sets an explicit key prefix for this field and its inner parts (`"{key}-year"`,
    /// `"{key}-month"`, `"{key}-day"`, `"{key}-picker"`, and `"{key}-calendar"` inside the
    /// popover).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.inner = self.inner.key(key);
        self
    }

    /// Sets the segment order (default [`DateOrder::Ymd`], `YYYY-MM-DD`).
    pub fn date_order(mut self, order: DateOrder) -> Self {
        self.inner = self.inner.date_order(order);
        self
    }

    /// Sets the segment order from a BCP 47 locale tag via [`DateOrder::from_locale`].
    pub fn locale(mut self, locale: &str) -> Self {
        self.inner = self.inner.locale(locale);
        self
    }

    /// Sets the inclusive minimum valid date.
    pub fn min(mut self, min: DateValue) -> Self {
        self.inner = self.inner.min(min);
        self
    }

    /// Sets the inclusive maximum valid date.
    pub fn max(mut self, max: DateValue) -> Self {
        self.inner = self.inner.max(max);
        self
    }

    /// Sets both inclusive minimum and maximum date bounds.
    pub fn range(mut self, range: RangeInclusive<DateValue>) -> Self {
        self.inner = self.inner.range(range);
        self
    }

    /// Highlights `date` as today in the calendar popover and uses it as the default month when
    /// opening an empty field.
    pub fn today(mut self, date: DateValue) -> Self {
        self.inner = self.inner.today(date);
        self
    }

    /// Sets the first column weekday of the calendar popover (default [`Weekday::Sunday`]).
    pub fn first_day_of_week(mut self, day: Weekday) -> Self {
        self.inner = self.inner.first_day_of_week(day);
        self
    }

    /// Marks dates matching `f` as disabled in both the calendar popover and typed validation.
    pub fn is_date_disabled(mut self, f: impl Fn(DateValue) -> bool + 'static) -> Self {
        self.inner = self.inner.is_date_disabled(f);
        self
    }

    /// Whether clearing a segment produces `None` (default `true`).
    pub fn allow_empty(mut self, allow: bool) -> Self {
        self.inner = self.inner.allow_empty(allow);
        self
    }

    /// Shows or hides the trailing calendar popover button (default `true`).
    pub fn show_picker(mut self, show: bool) -> Self {
        self.inner = self.inner.show_picker(show);
        self
    }

    /// Where the calendar popover opens relative to the field (default [`Placement::BottomStart`]).
    pub fn placement(mut self, placement: Placement) -> Self {
        self.inner = self.inner.placement(placement);
        self
    }

    /// Shows or hides the decorative leading calendar icon (defaults to `true` when
    /// `show_picker(false)`, and `false` when the trailing calendar button is shown).
    pub fn leading_icon(mut self, show: bool) -> Self {
        self.leading_icon = Some(show);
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

    /// Binds this field to its [`DateFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut DateFieldState + 'static,
    ) -> Self {
        self.inner = self.inner.on_edit(f);
        self.bind_popover = Some(bind_popover_for::<S>());
        self
    }

    /// Called whenever the accepted [`DateValue`] changes.
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, Option<DateValue>) + 'static) -> Self {
        self.inner = self.inner.on_change(f);
        self
    }

    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<DateValue>, &mut Tx) + 'static,
    ) -> Self {
        self.inner = self.inner.on_change_tx(f);
        self
    }

    /// Called when the user commits a value via Enter, blur, stepping, calendar pick, or
    /// assistive `SetValue`.
    pub fn on_commit<S: 'static>(mut self, f: impl Fn(&mut S, Option<DateValue>) + 'static) -> Self {
        self.inner = self.inner.on_commit(f);
        self
    }

    /// [`Self::on_commit`] with access to [`Tx`].
    pub fn on_commit_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<DateValue>, &mut Tx) + 'static,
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

    /// Builds the date field element and pushes its calendar [`Popover`](crate::Popover) into
    /// `layer` when open.
    pub fn build(self, k: &Kit, layer: &mut Vec<El>) -> El {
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
        let show_picker = self.inner.shows_picker();
        let show_leading = self.leading_icon.unwrap_or(!show_picker);
        let pr = if show_picker { 4.0 } else { m.padding_x };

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
            .render_segment(move |seg| {
                let min_width = if seg.segment == DateSegment::Year { 36.0 } else { 22.0 };
                look.render(seg, min_width)
            })
            .render_separator(move |glyph| separator_el(glyph, style, sep_color))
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

        let (box_el, popover_spec) = inner.build_parts();
        let field_el = field_shell(k, box_el, self.plain, self.visual_state, show_invalid, is_focused);
        match popover_spec {
            Some(spec) => wrap_styled_picker_popover(
                k,
                field_el,
                spec,
                self.bind_popover,
                self.width.is_none(),
                layer,
            ),
            None => field_el,
        }
    }
}

#[cfg(test)]
#[path = "field_tests.rs"]
mod tests;
