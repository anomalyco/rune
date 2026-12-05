//! Headless segmented civil date field ([`DateField`]) primitive (`role="group"` containing
//! `role="spinbutton"` year/month/day parts) with optional [`DatePicker`] popover coordination.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{El, KeyEvent, Tx, row, text};

use super::bind::{
    Bind, Erased, FocusFn, KeyFn, LensFn, OptLensFn, ValueFn, erase_lens, state, typed,
};
use super::calendar::{DateConstraints, DisabledDateFn};
use super::date_state::DateFieldState;
use super::machine::{
    DateSegment, DateSpec, PickerButtonState, SegmentState, date_segments, decorate_picker_button,
    decorate_segment, seg_key,
};
use super::picker::{DatePicker, DatePickerEmbed, DatePickerPopover};
use super::picker_state::DatePickerState;
use super::value::{DateOrder, DateValue, Weekday};
use super::wiring::DateWiring;
use crate::{Placement, content_key, nonblank};

type RenderSegment = Box<dyn Fn(SegmentState<'_, DateSegment>) -> El>;
type RenderSeparator = Box<dyn Fn(&'static str) -> El>;
type RenderPickerButton = Box<dyn Fn(PickerButtonState<'_>) -> El>;

/// Headless segmented civil date field (`role="group"` containing `role="spinbutton"` year, month,
/// and day parts) with optional calendar popover trigger button and pre-wired [`DatePicker`].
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
    label: Option<String>,
    description: Option<String>,
    invalid: bool,
    read_only: bool,
    disabled: bool,
    lens: Option<LensFn<DateFieldState>>,
    on_change: Option<ValueFn<DateValue>>,
    on_commit: Option<ValueFn<DateValue>>,
    on_focus_change: Option<FocusFn>,
    on_key: Option<KeyFn>,
    bind: Option<Rc<dyn Bind>>,
    container: Option<El>,
    segments_container: Option<El>,
    leading: Option<El>,
    render_segment: Option<RenderSegment>,
    render_separator: Option<RenderSeparator>,
    render_picker_button: Option<RenderPickerButton>,
}

impl DateField {
    /// Creates a headless date field displaying `state` (defaults to [`DateOrder::Ymd`],
    /// `allow_empty(true)`, `show_picker(true)`, [`Placement::BottomStart`]).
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
            label: None,
            description: None,
            invalid: false,
            read_only: false,
            disabled: false,
            lens: None,
            on_change: None,
            on_commit: None,
            on_focus_change: None,
            on_key: None,
            bind: None,
            container: None,
            segments_container: None,
            leading: None,
            render_segment: None,
            render_separator: None,
            render_picker_button: None,
        }
    }

    /// Reference to the snapshot [`DateFieldState`] passed to [`Self::new`].
    pub fn state_ref(&self) -> &DateFieldState {
        &self.state
    }

    /// Whether the builder was explicitly marked invalid.
    pub fn is_marked_invalid(&self) -> bool {
        self.invalid
    }

    /// Whether the trailing calendar popover button is enabled.
    pub fn shows_picker(&self) -> bool {
        self.show_picker
    }

    /// Sets an explicit key prefix (`"{key}-year"`, `"{key}-month"`, `"{key}-day"`,
    /// `"{key}-picker"`, `"{key}-calendar"`).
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

    /// Highlights `date` as today in the calendar popover and uses it as the default open month.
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

    /// Preferred placement of the calendar popover relative to the field.
    pub fn placement(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self
    }

    /// Accessible name for the `role="group"` container and calendar popover.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description for the `role="group"` container.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = nonblank(description);
        self
    }

    /// Marks the field invalid in addition to internal validation.
    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    /// Keeps focus and navigation while refusing edits, stepping, clearing, and opening the picker.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Disables the field and strips all input and assistive handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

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
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<DateValue>, &mut Tx) + 'static,
    ) -> Self {
        self.on_change =
            Some(Rc::new(move |s: &mut Erased, v, tx: &mut Tx| f(state::<S>(s), v, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called when the user commits a value via Enter, blur, stepping, calendar pick, or assistive
    /// `SetValue`.
    pub fn on_commit<S: 'static>(self, f: impl Fn(&mut S, Option<DateValue>) + 'static) -> Self {
        self.on_commit_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_commit`] with access to [`Tx`].
    pub fn on_commit_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<DateValue>, &mut Tx) + 'static,
    ) -> Self {
        self.on_commit =
            Some(Rc::new(move |s: &mut Erased, v, tx: &mut Tx| f(state::<S>(s), v, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called with `true` when focus enters the field and `false` when focus leaves it.
    pub fn on_focus_change<S: 'static>(
        mut self,
        f: impl Fn(&mut S, bool, &mut Tx) + 'static,
    ) -> Self {
        self.on_focus_change =
            Some(Rc::new(move |s: &mut Erased, focused, tx: &mut Tx| f(state::<S>(s), focused, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Intercepts keys while any segment inside the field has focus (`El::on_key`).
    pub fn on_key<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_key =
            Some(Rc::new(move |s: &mut Erased, ev, tx: &mut Tx| f(state::<S>(s), ev, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Supplies a custom outer group container [`El`] (defaults to unstyled `row()`).
    pub fn container(mut self, container: El) -> Self {
        self.container = Some(container);
        self
    }

    /// Supplies a custom inner segments row [`El`] (defaults to unstyled `row().key("segments")`).
    pub fn segments_container(mut self, container: El) -> Self {
        self.segments_container = Some(container);
        self
    }

    /// Optional leading decorative slot placed before the segments row.
    pub fn leading(mut self, leading: El) -> Self {
        self.leading = Some(leading);
        self
    }

    /// Render-prop slot invoked for every visible [`DateSegment`].
    pub fn render_segment(
        mut self,
        render: impl Fn(SegmentState<'_, DateSegment>) -> El + 'static,
    ) -> Self {
        self.render_segment = Some(Box::new(render));
        self
    }

    /// Render-prop slot invoked for the separator glyph (`"-"` or `"/"`) between date segments.
    pub fn render_separator(mut self, render: impl Fn(&'static str) -> El + 'static) -> Self {
        self.render_separator = Some(Box::new(render));
        self
    }

    /// Render-prop slot invoked for the trailing calendar popover trigger button.
    pub fn render_picker_button(
        mut self,
        render: impl Fn(PickerButtonState<'_>) -> El + 'static,
    ) -> Self {
        self.render_picker_button = Some(Box::new(render));
        self
    }

    /// Builds the field [`El`] and returns its optional pre-wired [`DatePickerPopover`] handle so
    /// custom design systems can wrap the field and calendar in their own shell and popover chrome.
    pub fn build_parts(self) -> (El, Option<DatePickerPopover>) {
        let disabled = self.disabled;
        let constraints = DateConstraints::normalized(self.min, self.max, self.is_date_disabled);
        let spec =
            DateSpec { order: self.order, constraints: constraints.clone(), allow_empty: self.allow_empty };
        let show_invalid = (self.invalid || self.state.is_invalid()) && !disabled;
        let prefix = self.key.clone().unwrap_or_else(|| format!("date-{}", self.state.id));
        let popover_key = format!("{prefix}-popover");
        let calendar_key = format!("{prefix}-calendar");
        let picker_btn_key = seg_key(&prefix, "picker");
        let picker_open =
            self.show_picker && !disabled && !self.read_only && self.state.is_picker_open();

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

        let mut seg_row = self.segments_container.unwrap_or_else(row);
        if seg_row.key_ref().is_none() {
            seg_row = seg_row.key("segments");
        }
        for (idx, dseg) in date_segments(spec.order).into_iter().enumerate() {
            if idx > 0 {
                let glyph = spec.order.separator();
                let sep_el = match &self.render_separator {
                    Some(f) => f(glyph),
                    None => text(glyph).unselectable().a11y_hidden(),
                };
                seg_row = seg_row.child(sep_el);
            }
            let fmt = self.state.format_segment(dseg);
            let active = !disabled && self.state.phase.active_segment() == Some(dseg);
            let key = seg_key(&prefix, dseg.key_suffix());
            let visual = match &self.render_segment {
                Some(f) => f(SegmentState {
                    segment: dseg,
                    key: &key,
                    label: dseg.label(),
                    display: &fmt.display,
                    placeholder: fmt.placeholder,
                    active,
                    invalid: show_invalid,
                    read_only: self.read_only,
                    disabled,
                    range: fmt.range,
                    a11y_value: &fmt.a11y_value,
                }),
                None => row().child(text(fmt.display).unselectable().a11y_hidden()),
            };
            let mut seg_el = decorate_segment(
                visual,
                key,
                dseg.label(),
                fmt.a11y_value,
                fmt.range,
                show_invalid,
                self.read_only,
                disabled,
            );
            if let Some(w) = &wire {
                seg_el = w.bind_segment(seg_el, dseg);
            }
            seg_row = seg_row.child(seg_el);
        }

        let mut box_el =
            self.container.unwrap_or_else(row).role("group").invalid(show_invalid).disabled(disabled);
        if let Some(key) = self.key
            && box_el.key_ref().is_none()
        {
            box_el = box_el.key(key);
        }
        if let Some(label) = self.label.as_ref() {
            box_el = box_el.label(label.clone());
        }
        if let Some(desc) = self.description {
            box_el = box_el.description(desc);
        }
        if let Some(leading) = self.leading {
            box_el = box_el.child(leading);
        }
        box_el = box_el.child(seg_row);

        let controls = content_key(&popover_key);
        if self.show_picker {
            let picker_disabled = disabled || self.read_only;
            let visual = match &self.render_picker_button {
                Some(f) => f(PickerButtonState {
                    key: &picker_btn_key,
                    open: picker_open,
                    disabled: picker_disabled,
                    controls: Some(&controls),
                }),
                None => row().child(text("...").unselectable().a11y_hidden()),
            };
            let mut btn = decorate_picker_button(
                visual,
                picker_btn_key.clone(),
                picker_open,
                Some(controls),
                picker_disabled,
            );
            if !picker_disabled && let Some(w) = &wire {
                btn = w.bind_picker_toggle(btn);
            }
            box_el = box_el.child(btn);
        }

        if let Some(w) = &wire {
            box_el = w.bind_container(box_el, self.on_focus_change);
        }

        if !self.show_picker {
            return (box_el, None);
        }

        let popover_label = self.label.unwrap_or_else(|| "Choose date".to_owned());
        let (pop_bind, on_close) = match &wire {
            Some(w) => {
                let (lens, btn_key) = (Rc::clone(&w.lens), picker_btn_key.clone());
                (
                    Some(Rc::clone(&w.bind)),
                    Some(Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                        lens(s).close_picker();
                        tx.focus(btn_key.clone(), true);
                    }) as super::bind::TxFn),
                )
            }
            None => (None, None),
        };
        let picker = (picker_open)
            .then(|| self.state.picker())
            .flatten()
            .map(|picker_state| match &wire {
                Some(w) => {
                    let lens = Rc::clone(&w.lens);
                    let lens_opt: OptLensFn<DatePickerState> =
                        Rc::new(move |s: &mut Erased| lens(s).picker_mut());
                    let (lens_s, on_change, on_commit, btn_key_s) = (
                        Rc::clone(&w.lens),
                        w.on_change.clone(),
                        w.on_commit.clone(),
                        picker_btn_key.clone(),
                    );
                    let on_select = Rc::new(move |s: &mut Erased, picked: DateValue, tx: &mut Tx| {
                        let st = lens_s(s);
                        let changed = st.value() != Some(picked);
                        st.set_value(Some(picked));
                        st.close_picker();
                        tx.focus(btn_key_s.clone(), true);
                        if changed && let Some(cb) = &on_change {
                            cb(s, Some(picked), tx);
                        }
                        if let Some(cb) = &on_commit {
                            cb(s, Some(picked), tx);
                        }
                    });
                    let (lens_e, btn_key_e) = (Rc::clone(&w.lens), picker_btn_key.clone());
                    let on_escape = Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                        lens_e(s).close_picker();
                        tx.focus(btn_key_e.clone(), true);
                    });
                    DatePicker::with_erased(
                        picker_state,
                        DatePickerEmbed {
                            key: calendar_key.clone(),
                            label: Some(popover_label.clone()),
                            today: self.today,
                            min: constraints.min,
                            max: constraints.max,
                            first_day_of_week: self.first_day_of_week,
                            is_disabled: constraints.disabled,
                            bind: Some(Rc::clone(&w.bind)),
                            lens: Some(lens_opt),
                            on_select: Some(on_select),
                            on_escape: Some(on_escape),
                        },
                    )
                }
                None => DatePicker::with_erased(
                    picker_state,
                    DatePickerEmbed {
                        key: calendar_key.clone(),
                        label: Some(popover_label.clone()),
                        today: self.today,
                        min: constraints.min,
                        max: constraints.max,
                        first_day_of_week: self.first_day_of_week,
                        is_disabled: constraints.disabled,
                        bind: None,
                        lens: None,
                        on_select: None,
                        on_escape: None,
                    },
                ),
            });

        let pop = DatePickerPopover::new(
            popover_key,
            calendar_key,
            picker_btn_key,
            popover_label,
            self.placement,
            picker_open,
            pop_bind,
            on_close,
            picker,
        );
        (box_el, Some(pop))
    }

    /// Builds the headless date field and mounts its unstyled calendar [`Popover`](crate::Popover)
    /// into `layer` when `show_picker` and open.
    pub fn build(self, layer: &mut Vec<El>) -> El {
        let (field_el, popover) = self.build_parts();
        match popover {
            Some(pop) => pop.build_popover(field_el, None, layer),
            None => field_el,
        }
    }
}

