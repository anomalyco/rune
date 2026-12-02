//! Combined segmented local date and time field ([`DateTimeField`]), composing date segments
//! with [`TimeFieldState`](super::TimeFieldState) in one field shell and exposing a trailing
//! calendar trigger hook so a date-picker popover plugs straight in.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{El, KeyEvent, TextStyle, Tx, el, row};

use super::DateTimeFieldState;
use super::bind::{Bind, Erased, FocusFn, KeyFn, LensFn, TxFn, ValueFn, erase_lens, state, typed};
use super::machine::{
    DateSegment, DateTimeSegment, DateTimeSpec, TimeSegment, TimeSpec, date_segments,
    time_segments,
};
use super::segment_ui::{
    SegmentProps, build_segment, field_colors_and_height, leading_icon, seg_key, section_divider,
    separator,
};
use super::picker::{
    DtPickerConfig, DtPickerHooks, DtPickerOptions, build_picker_button, make_toggle_handler,
    wrap_with_picker_popover,
};
use super::value::{DateOrder, DateTimeValue, DateValue, HourCycle, Weekday};
use super::wiring::DateTimeWiring;
use crate::controls::text_input::field_shell;
use crate::overlays::overlay::content_key;
use crate::{Kit, Placement, State, glyphs};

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
    state: DateTimeFieldState,
    key: Option<String>,
    order: DateOrder,
    cycle: HourCycle,
    show_seconds: bool,
    minute_step: u8,
    second_step: u8,
    min: Option<DateTimeValue>,
    max: Option<DateTimeValue>,
    allow_empty: bool,
    leading_icon: Option<bool>,
    date_picker_open: bool,
    date_picker_controls: Option<String>,
    on_date_picker_toggle: Option<TxFn>,
    picker_opts: DtPickerOptions,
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
    lens: Option<LensFn<DateTimeFieldState>>,
    on_change: Option<ValueFn<DateTimeValue>>,
    on_commit: Option<ValueFn<DateTimeValue>>,
    on_focus_change: Option<FocusFn>,
    on_key: Option<KeyFn>,
    bind: Option<Rc<dyn Bind>>,
}

impl DateTimeField {
    /// Creates a combined date-time field displaying `state`. Defaults to [`DateOrder::Ymd`],
    /// [`HourCycle::H24`], minute precision, `allow_empty(true)`, and width `Some(260.0)`.
    pub fn new(state: &DateTimeFieldState) -> DateTimeField {
        DateTimeField {
            state: state.clone(),
            key: None,
            order: DateOrder::Ymd,
            cycle: HourCycle::H24,
            show_seconds: false,
            minute_step: 1,
            second_step: 1,
            min: None,
            max: None,
            allow_empty: true,
            leading_icon: None,
            date_picker_open: false,
            date_picker_controls: None,
            on_date_picker_toggle: None,
            picker_opts: DtPickerOptions::default(),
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
            lens: None,
            on_change: None,
            on_commit: None,
            on_focus_change: None,
            on_key: None,
            bind: None,
        }
    }

    /// Sets an explicit key prefix for this field and its inner segments (`"{key}-year"`,
    /// `"{key}-month"`, `"{key}-day"`, `"{key}-hour"`, `"{key}-minute"`, `"{key}-second"`,
    /// `"{key}-period"`, and `"{key}-picker"` for the optional calendar button).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Sets the date segment order (default [`DateOrder::Ymd`]).
    pub fn date_order(mut self, order: DateOrder) -> Self {
        self.order = order;
        self
    }
    /// Sets the date segment order from a BCP 47 locale tag via [`DateOrder::from_locale`].
    pub fn locale(mut self, locale: &str) -> Self {
        self.order = DateOrder::from_locale(locale);
        self
    }
    /// Highlights `date` as today in [`Self::build_with_picker`]'s calendar popover.
    pub fn today(mut self, date: DateValue) -> Self {
        self.picker_opts.today = Some(date);
        self
    }
    /// Sets the first weekday column in [`Self::build_with_picker`]'s calendar popover.
    pub fn first_day_of_week(mut self, day: Weekday) -> Self {
        self.picker_opts.first_day_of_week = day;
        self
    }
    /// Marks matching dates as disabled in [`Self::build_with_picker`]'s calendar popover.
    pub fn is_date_disabled(mut self, f: impl Fn(DateValue) -> bool + 'static) -> Self {
        self.picker_opts.is_date_disabled = Some(Rc::new(f));
        self
    }
    /// Placement of [`Self::build_with_picker`]'s calendar popover (default [`Placement::BottomStart`]).
    pub fn placement(mut self, placement: Placement) -> Self {
        self.picker_opts.placement = placement;
        self
    }

    /// Sets the 12-hour or 24-hour time cycle (default [`HourCycle::H24`]).
    pub fn hour_cycle(mut self, cycle: HourCycle) -> Self {
        self.cycle = cycle;
        self
    }

    /// Shorthand for selecting 12-hour (`true`) vs 24-hour (`false`) time mode.
    pub fn hour_12(mut self, use_12_hour: bool) -> Self {
        self.cycle = if use_12_hour { HourCycle::H12 } else { HourCycle::H24 };
        self
    }

    /// Shows or hides the seconds segment. Default `false`.
    pub fn show_seconds(mut self, show: bool) -> Self {
        self.show_seconds = show;
        self
    }

    /// Sets the minute increment used by `Up`/`Down` stepping (clamped to `1..=59`, default `1`).
    pub fn minute_step(mut self, step: u8) -> Self {
        self.minute_step = step;
        self
    }

    /// Sets the second increment used by `Up`/`Down` stepping (clamped to `1..=59`, default `1`).
    pub fn second_step(mut self, step: u8) -> Self {
        self.second_step = step;
        self
    }

    /// Sets the inclusive minimum valid local date-time.
    pub fn min(mut self, min: DateTimeValue) -> Self {
        self.min = Some(min);
        self
    }

    /// Sets the inclusive maximum valid local date-time.
    pub fn max(mut self, max: DateTimeValue) -> Self {
        self.max = Some(max);
        self
    }

    /// Sets both inclusive minimum and maximum local date-time bounds.
    pub fn range(mut self, range: RangeInclusive<DateTimeValue>) -> Self {
        self.min = Some(*range.start());
        self.max = Some(*range.end());
        self
    }

    /// Whether clearing a segment produces `None` (default `true`).
    pub fn allow_empty(mut self, allow: bool) -> Self {
        self.allow_empty = allow;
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
        self.date_picker_open = open;
        self
    }

    /// Names the mounted calendar popover's key for `aria-controls` on the trigger button.
    pub fn date_picker_controls(mut self, key: impl Into<String>) -> Self {
        self.date_picker_controls = Some(key.into());
        self
    }

    /// Displays a trailing calendar button (`role="button"`, `aria-haspopup="dialog"`) that calls
    /// `f` when pressed, ready to open a calendar popover anchored to this field.
    pub fn on_date_picker_toggle<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_date_picker_toggle = Some(Rc::new(move |s: &mut Erased, tx: &mut Tx| f(state::<S>(s), tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Accessible name for the outer `group` (not drawn; wrap in [`crate::Field`] for a visible
    /// label).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Accessible description for the outer `group` (not drawn).
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Uses the large field height (`FieldMetrics::large_height`, 32 pt by default).
    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    /// Overrides the segment text style (defaults to `k.ty.ui_compact`).
    pub fn text_style(mut self, style: TextStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Overrides the box height in points (clamped to at least the text style's line height).
    pub fn height(mut self, points: f32) -> Self {
        self.height = Some(points.max(1.0));
        self
    }

    /// Width in points (default `Some(260.0)`); pass `None` to fill the parent.
    pub fn width(mut self, width: Option<f32>) -> Self {
        self.width = width;
        self
    }

    /// Borderless appearance with no fill, shadow, hover tint, or focus outline.
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// Marks the field invalid in addition to internal out-of-range validation.
    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    /// Keeps focus and navigation while refusing edits, stepping, clearing, and calendar picks.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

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
        self.lens = Some(erase_lens::<S, DateTimeFieldState>(f));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called whenever the accepted [`DateTimeValue`] changes.
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, Option<DateTimeValue>) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(mut self, f: impl Fn(&mut S, Option<DateTimeValue>, &mut Tx) + 'static) -> Self {
        self.on_change = Some(Rc::new(move |s: &mut Erased, v, tx: &mut Tx| f(state::<S>(s), v, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called when the user commits a value via Enter, blur, stepping, or assistive `SetValue`.
    pub fn on_commit<S: 'static>(self, f: impl Fn(&mut S, Option<DateTimeValue>) + 'static) -> Self {
        self.on_commit_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_commit`] with access to [`Tx`].
    pub fn on_commit_tx<S: 'static>(mut self, f: impl Fn(&mut S, Option<DateTimeValue>, &mut Tx) + 'static) -> Self {
        self.on_commit = Some(Rc::new(move |s: &mut Erased, v, tx: &mut Tx| f(state::<S>(s), v, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called with `true` when focus enters the field and `false` when focus leaves it.
    pub fn on_focus_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_focus_change = Some(Rc::new(move |s: &mut Erased, focused, tx: &mut Tx| f(state::<S>(s), focused, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Intercepts keys while any segment inside the field has focus (`El::on_key`).
    pub fn on_key<S: 'static>(mut self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.on_key = Some(Rc::new(move |s: &mut Erased, ev, tx: &mut Tx| f(state::<S>(s), ev, tx)));
        self.bind = Some(typed::<S>());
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
        let time_spec = TimeSpec::normalized(
            self.cycle,
            self.show_seconds,
            self.minute_step,
            self.second_step,
            None,
            None,
            self.allow_empty,
        );
        let spec = DateTimeSpec::normalized(self.order, time_spec, self.min, self.max);
        let show_invalid = (self.invalid || self.state.is_invalid()) && !disabled;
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
        let prefix = self.key.clone().unwrap_or_else(|| format!("datetime-{}", self.state.id));
        let built_in_picker = layer.is_some() && self.on_date_picker_toggle.is_none();
        let has_picker = built_in_picker || self.on_date_picker_toggle.is_some();
        let show_leading = self.leading_icon.unwrap_or(!has_picker);
        let popover_key = format!("{prefix}-popover");
        let calendar_key = format!("{prefix}-calendar");
        let picker_btn_key = seg_key(&prefix, "picker");
        let picker_open = if built_in_picker {
            !disabled && !self.read_only && self.state.is_picker_open()
        } else {
            self.date_picker_open
        };

        let wire = (!disabled)
            .then(|| {
                let bind = self.bind.as_ref()?;
                let lens = self.lens.as_ref()?;
                Some(DateTimeWiring {
                    bind: Rc::clone(bind),
                    lens: Rc::clone(lens),
                    on_change: self.on_change.clone(),
                    on_commit: self.on_commit.clone(),
                    on_key: self.on_key.clone(),
                    spec,
                    prefix: Rc::from(prefix.as_str()),
                    read_only: self.read_only,
                })
            })
            .flatten();

        let make_seg = |seg: DateTimeSegment, min_width: f32| {
            let fmt = self.state.format_segment(seg, &spec);
            let active = !disabled && self.state.phase.active_segment() == Some(seg);
            let seg_el = build_segment(
                k,
                SegmentProps {
                    key: seg_key(&prefix, seg.key_suffix()),
                    label: seg.label(),
                    display: fmt.display,
                    placeholder: fmt.placeholder,
                    active,
                    invalid: show_invalid,
                    read_only: self.read_only,
                    disabled,
                    min_width,
                    range: fmt.range,
                    a11y_value: fmt.a11y_value,
                    style,
                    ink,
                    hint,
                },
            );
            match &wire {
                Some(w) => w.bind_segment(seg_el, seg),
                None => seg_el,
            }
        };

        let mut seg_row = row().key("segments").grow(1.0).shrink().min_w(0.0).center_y().gap(1.0);
        for (idx, dseg) in date_segments(spec.order).into_iter().enumerate() {
            if idx > 0 {
                seg_row = seg_row.child(separator(k, spec.order.separator(), style, disabled));
            }
            let min_width = if dseg == DateSegment::Year { 36.0 } else { 22.0 };
            seg_row = seg_row.child(make_seg(DateTimeSegment::Date(dseg), min_width));
        }
        seg_row = seg_row.child(section_divider(k));
        for (idx, tseg) in time_segments(spec.time.cycle, spec.time.show_seconds).into_iter().enumerate() {
            if idx > 0 {
                match tseg {
                    TimeSegment::Minute | TimeSegment::Second => {
                        seg_row = seg_row.child(separator(k, ":", style, disabled));
                    }
                    TimeSegment::Period => seg_row = seg_row.child(el().w(4.0).a11y_hidden()),
                    TimeSegment::Hour => {}
                }
            }
            let min_width = if tseg == TimeSegment::Period { 28.0 } else { 22.0 };
            seg_row = seg_row.child(make_seg(DateTimeSegment::Time(tseg), min_width));
        }

        let pr = if has_picker { 4.0 } else { m.padding_x };
        let mut box_el = row()
            .role("group")
            .h(height)
            .pl(m.padding_x)
            .pr(pr)
            .gap(6.0)
            .center_y()
            .invalid(show_invalid)
            .disabled(disabled);
        if let Some(key) = self.key {
            box_el = box_el.key(key);
        }
        if let Some(label) = self.label.as_ref().filter(|l| !l.trim().is_empty()) {
            box_el = box_el.label(label.clone());
        }
        if let Some(desc) = self.description.filter(|d| !d.trim().is_empty()) {
            box_el = box_el.description(desc);
        }
        box_el = match self.width {
            Some(w) => box_el.w(w),
            None => box_el.w_full(),
        };
        if show_leading {
            box_el = box_el.child(leading_icon(k, &glyphs::CALENDAR, 14.0));
        }
        box_el = box_el.child(seg_row);

        if has_picker {
            let toggle = self.on_date_picker_toggle.or_else(|| {
                wire.as_ref().map(|w| {
                    make_toggle_handler(
                        Rc::clone(&w.lens),
                        calendar_key.clone(),
                        picker_btn_key.clone(),
                        self.picker_opts.today,
                        spec.min.map(DateTimeValue::date),
                        spec.max.map(DateTimeValue::date),
                    )
                })
            });
            let controls = if built_in_picker { Some(content_key(&popover_key)) } else { self.date_picker_controls };
            box_el = box_el.child(build_picker_button(
                k,
                picker_btn_key.clone(),
                height,
                picker_open,
                controls,
                disabled || self.read_only,
                self.bind.as_ref(),
                toggle,
            ));
        }

        if let Some(w) = &wire {
            box_el = w.bind_container(box_el, self.on_focus_change);
        }

        let field_el = field_shell(k, box_el, self.plain, self.visual_state, show_invalid, self.state.is_focused());
        if let Some(layer) = layer && built_in_picker {
            let hooks = wire.map(|w| DtPickerHooks {
                bind: w.bind,
                lens: w.lens,
                on_change: w.on_change,
                on_commit: w.on_commit,
            });
            let cfg = DtPickerConfig {
                popover_key,
                calendar_key,
                picker_btn_key,
                label: self.label,
                placement: self.picker_opts.placement,
                today: self.picker_opts.today,
                first_day_of_week: self.picker_opts.first_day_of_week,
                is_date_disabled: self.picker_opts.is_date_disabled,
                spec,
                open: picker_open,
                full_width: self.width.is_none(),
            };
            return wrap_with_picker_popover(k, field_el, &self.state, cfg, hooks, layer);
        }
        field_el
    }
}

#[cfg(test)]
#[path = "date_time_tests.rs"]
mod tests;
