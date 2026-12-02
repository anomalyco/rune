//! Segmented civil date input ([`DateField`]) with an attached [`DatePicker`] [`Popover`].

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{El, HasPopup, KeyEvent, TextStyle, Tx, icon, row};

use super::DatePicker;
use super::calendar::{DateConstraints, DisabledDateFn};
use super::field_state::{DateFieldState, DateSpec};
use super::wiring::DateWiring;
use crate::controls::text_input::field_shell;
use crate::controls::time_field::bind::{
    Bind, Erased, FocusFn, KeyFn, LensFn, OptLensFn, ValueFn, erase_lens, state, typed,
};
use crate::controls::time_field::machine::{DateSegment, date_segments};
use crate::controls::time_field::segment_ui::{
    SegmentProps, build_segment, field_colors_and_height, leading_icon, seg_key, separator,
};
use crate::overlays::overlay::content_key;
use crate::{DateOrder, DateValue, Kit, Placement, Popover, State, Weekday, glyphs};

/// Segmented local civil date field (`role="group"` containing `role="spinbutton"` year, month,
/// and day parts) paired with a trailing calendar button that opens a [`DatePicker`] inside a
/// [`Popover`].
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
    state: DateFieldState,
    key: Option<String>,
    order: DateOrder,
    min: Option<DateValue>,
    max: Option<DateValue>,
    today: Option<DateValue>,
    first_day_of_week: Weekday,
    is_date_disabled: Option<DisabledDateFn>,
    allow_empty: bool,
    show_picker: bool,
    placement: Placement,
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
    lens: Option<LensFn<DateFieldState>>,
    on_change: Option<ValueFn<DateValue>>,
    on_commit: Option<ValueFn<DateValue>>,
    on_focus_change: Option<FocusFn>,
    on_key: Option<KeyFn>,
    bind: Option<Rc<dyn Bind>>,
}

impl DateField {
    /// Creates a date field displaying `state`. Defaults to [`DateOrder::Ymd`] (`YYYY-MM-DD`),
    /// `allow_empty(true)`, `show_picker(true)`, `Placement::BottomStart`, and width `Some(164.0)`.
    pub fn new(state: &DateFieldState) -> DateField {
        DateField {
            state: state.clone(),
            key: None,
            order: DateOrder::Ymd,
            min: None,
            max: None,
            today: None,
            first_day_of_week: Weekday::Sunday,
            is_date_disabled: None,
            allow_empty: true,
            show_picker: true,
            placement: Placement::BottomStart,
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
            lens: None,
            on_change: None,
            on_commit: None,
            on_focus_change: None,
            on_key: None,
            bind: None,
        }
    }

    /// Sets an explicit key prefix for this field and its inner parts (`"{key}-year"`,
    /// `"{key}-month"`, `"{key}-day"`, `"{key}-picker"`, and `"{key}-calendar"` inside the
    /// popover).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Sets the segment order (default [`DateOrder::Ymd`], `YYYY-MM-DD`).
    pub fn date_order(mut self, order: DateOrder) -> Self {
        self.order = order;
        self
    }

    /// Sets the segment order from a BCP 47 locale tag via [`DateOrder::from_locale`].
    pub fn locale(mut self, locale: &str) -> Self {
        self.order = DateOrder::from_locale(locale);
        self
    }

    /// Sets the inclusive minimum valid date.
    pub fn min(mut self, min: DateValue) -> Self {
        self.min = Some(min);
        self
    }

    /// Sets the inclusive maximum valid date.
    pub fn max(mut self, max: DateValue) -> Self {
        self.max = Some(max);
        self
    }

    /// Sets both inclusive minimum and maximum date bounds.
    pub fn range(mut self, range: RangeInclusive<DateValue>) -> Self {
        self.min = Some(*range.start());
        self.max = Some(*range.end());
        self
    }

    /// Highlights `date` as today in the calendar popover and uses it as the default month when
    /// opening an empty field.
    pub fn today(mut self, date: DateValue) -> Self {
        self.today = Some(date);
        self
    }

    /// Sets the first column weekday of the calendar popover (default [`Weekday::Sunday`]).
    pub fn first_day_of_week(mut self, day: Weekday) -> Self {
        self.first_day_of_week = day;
        self
    }

    /// Marks dates matching `f` as disabled in both the calendar popover and typed validation.
    pub fn is_date_disabled(mut self, f: impl Fn(DateValue) -> bool + 'static) -> Self {
        self.is_date_disabled = Some(Rc::new(f));
        self
    }

    /// Whether clearing a segment produces `None` (default `true`).
    pub fn allow_empty(mut self, allow: bool) -> Self {
        self.allow_empty = allow;
        self
    }

    /// Shows or hides the trailing calendar popover button (default `true`).
    pub fn show_picker(mut self, show: bool) -> Self {
        self.show_picker = show;
        self
    }

    /// Where the calendar popover opens relative to the field (default [`Placement::BottomStart`]).
    pub fn placement(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self
    }

    /// Shows or hides the decorative leading calendar icon (defaults to `true` when
    /// `show_picker(false)`, and `false` when the trailing calendar button is shown).
    pub fn leading_icon(mut self, show: bool) -> Self {
        self.leading_icon = Some(show);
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

    /// Width in points (default `Some(164.0)`); pass `None` to fill the parent.
    pub fn width(mut self, width: Option<f32>) -> Self {
        self.width = width;
        self
    }

    /// Borderless appearance with no fill, shadow, hover tint, or focus outline.
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// Marks the field invalid in addition to internal out-of-range / disabled validation.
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

    /// Binds this field to its [`DateFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut DateFieldState + 'static,
    ) -> Self {
        self.lens = Some(erase_lens::<S, DateFieldState>(f));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called whenever the accepted [`DateValue`] changes.
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, Option<DateValue>) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(mut self, f: impl Fn(&mut S, Option<DateValue>, &mut Tx) + 'static) -> Self {
        self.on_change = Some(Rc::new(move |s: &mut Erased, v, tx: &mut Tx| f(state::<S>(s), v, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called when the user commits a value via Enter, blur, stepping, calendar pick, or
    /// assistive `SetValue`.
    pub fn on_commit<S: 'static>(self, f: impl Fn(&mut S, Option<DateValue>) + 'static) -> Self {
        self.on_commit_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_commit`] with access to [`Tx`].
    pub fn on_commit_tx<S: 'static>(mut self, f: impl Fn(&mut S, Option<DateValue>, &mut Tx) + 'static) -> Self {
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

    /// Builds the date field element and pushes its calendar [`Popover`] into `layer` when open.
    pub fn build(self, k: &Kit, layer: &mut Vec<El>) -> El {
        let disabled = self.visual_state == State::Disabled;
        let constraints = DateConstraints::normalized(self.min, self.max, self.is_date_disabled);
        let spec = DateSpec { order: self.order, constraints: constraints.clone(), allow_empty: self.allow_empty };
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
        let prefix = self.key.clone().unwrap_or_else(|| format!("date-{}", self.state.id));
        let popover_key = format!("{prefix}-popover");
        let calendar_key = format!("{prefix}-calendar");
        let picker_btn_key = seg_key(&prefix, "picker");
        let picker_open = self.show_picker && !disabled && !self.read_only && self.state.is_picker_open();
        let show_leading = self.leading_icon.unwrap_or(!self.show_picker);

        let wire = (!disabled)
            .then(|| {
                let bind = self.bind.as_ref()?;
                let lens = self.lens.as_ref()?;
                Some(DateWiring {
                    bind: Rc::clone(bind),
                    lens: Rc::clone(lens),
                    on_change: self.on_change.clone(),
                    on_commit: self.on_commit.clone(),
                    on_key: self.on_key.clone(),
                    spec: spec.clone(),
                    prefix: Rc::from(prefix.as_str()),
                    calendar_key: Rc::from(calendar_key.as_str()),
                    today: self.today,
                    show_picker: self.show_picker,
                    read_only: self.read_only,
                })
            })
            .flatten();

        let mut seg_row = row().key("segments").grow(1.0).shrink().min_w(0.0).center_y().gap(1.0);
        for (idx, dseg) in date_segments(spec.order).into_iter().enumerate() {
            if idx > 0 {
                seg_row = seg_row.child(separator(k, spec.order.separator(), style, disabled));
            }
            let fmt = self.state.format_segment(dseg);
            let active = !disabled && self.state.phase.active_segment() == Some(dseg);
            let min_width = if dseg == DateSegment::Year { 36.0 } else { 22.0 };
            let seg_el = build_segment(
                k,
                SegmentProps {
                    key: seg_key(&prefix, dseg.key_suffix()),
                    label: dseg.label(),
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
            let seg_el = match &wire {
                Some(w) => w.bind_segment(seg_el, dseg),
                None => seg_el,
            };
            seg_row = seg_row.child(seg_el);
        }

        let pr = if self.show_picker { 4.0 } else { m.padding_x };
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

        if self.show_picker {
            let btn_side = (height - 6.0).clamp(18.0, 24.0);
            let picker_disabled = disabled || self.read_only;
            let icon_color = if picker_disabled { k.c.icon_faint } else { k.c.icon_muted };
            let mut btn = row()
                .key(picker_btn_key.clone())
                .role("button")
                .label("Choose date")
                .has_popup(HasPopup::Dialog)
                .expanded(picker_open)
                .controls(content_key(&popover_key))
                .size(btn_side, btn_side)
                .center()
                .radius(k.radius.sm)
                .child(icon(&glyphs::CALENDAR, 14.0).color(icon_color))
                .disabled(picker_disabled);
            if !picker_disabled {
                btn = k.interactive(btn.focusable(true).hit());
                if let Some(w) = &wire {
                    btn = w.bind_picker_toggle(btn);
                }
            }
            box_el = box_el.child(btn);
        }

        if let Some(w) = &wire {
            box_el = w.bind_container(box_el, self.on_focus_change);
        }

        let field_el = field_shell(
            k,
            box_el,
            self.plain,
            self.visual_state,
            show_invalid,
            self.state.is_focused(),
        );

        if !self.show_picker {
            return field_el;
        }

        let popover_label = self
            .label
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| "Choose date".to_owned());
        let mut popover = Popover::new(&popover_key)
            .trigger(field_el)
            .label(popover_label.clone())
            .placement(self.placement)
            .padding(8.0)
            .open(picker_open);

        if let Some(w) = &wire {
            let (lens, btn_key) = (Rc::clone(&w.lens), picker_btn_key.clone());
            popover = w.bind.popover_close(
                popover,
                Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                    lens(s).close_picker();
                    tx.focus(btn_key.clone(), true);
                }),
            );
        }

        if picker_open && let Some(picker_state) = self.state.picker() {
            let picker_el = match &wire {
                Some(w) => {
                    let lens_opt: OptLensFn<super::DatePickerState> = {
                        let lens = Rc::clone(&w.lens);
                        Rc::new(move |s: &mut Erased| lens(s).picker_mut())
                    };
                    let on_select = {
                        let lens = Rc::clone(&w.lens);
                        let on_change = w.on_change.clone();
                        let on_commit = w.on_commit.clone();
                        let btn_key = picker_btn_key.clone();
                        Rc::new(move |s: &mut Erased, picked: DateValue, tx: &mut Tx| {
                            let st = lens(s);
                            let changed = st.value() != Some(picked);
                            st.set_value(Some(picked));
                            st.close_picker();
                            tx.focus(btn_key.clone(), true);
                            if changed && let Some(cb) = &on_change {
                                cb(s, Some(picked), tx);
                            }
                            if let Some(cb) = &on_commit {
                                cb(s, Some(picked), tx);
                            }
                        })
                    };
                    let on_escape = {
                        let lens = Rc::clone(&w.lens);
                        let btn_key = picker_btn_key;
                        Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                            lens(s).close_picker();
                            tx.focus(btn_key.clone(), true);
                        })
                    };
                    DatePicker::with_erased(
                        picker_state,
                        calendar_key,
                        Some(popover_label),
                        self.today,
                        constraints.min,
                        constraints.max,
                        self.first_day_of_week,
                        constraints.disabled,
                        Some(Rc::clone(&w.bind)),
                        Some(lens_opt),
                        Some(on_select),
                        Some(on_escape),
                    )
                    .build(k)
                }
                None => DatePicker::with_erased(
                    picker_state,
                    calendar_key,
                    Some(popover_label),
                    self.today,
                    constraints.min,
                    constraints.max,
                    self.first_day_of_week,
                    constraints.disabled,
                    None,
                    None,
                    None,
                    None,
                )
                .build(k),
            };
            popover = popover.child(picker_el);
        }

        let out = popover.build(k, layer);
        if self.width.is_none() { out.w_full() } else { out }
    }
}

#[cfg(test)]
#[path = "field_tests.rs"]
mod tests;
