//! Headless combined segmented date-time field ([`DateTimeField`]) primitive (`role="group"`
//! containing date and time `role="spinbutton"` parts) with optional calendar popover coordination.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{BoolHandler, El, KeyEvent, KeyHandler, Tx, TxHandler, el, row, text};

use super::bind::{
    LegacyCloseFn, ValueFn, erase_bool, erase_key, erase_lens, erase_notify, erase_tx,
    state_any,
};
use super::calendar::{DisabledDateFn, day_key};
use super::dt_state::DateTimeFieldState;
use super::machine::{
    DateTimeSegment, DateTimeSpec, PickerButtonState, SegmentState, TimeSegment, TimeSeparator,
    TimeSpec, date_segments, decorate_picker_button, decorate_segment, seg_key, time_segments,
};
use super::picker::{DatePicker, DatePickerEmbed, DatePickerPopover};
use super::picker_state::DatePickerState;
use super::value::{DateOrder, DateTimeValue, DateValue, HourCycle, Weekday};
use super::wiring::DateTimeWiring;
use crate::{Lens, Notify, OptionalLens, Placement, content_key, nonblank, pin_opt_lens};

type RenderSegment = Box<dyn Fn(SegmentState<'_, DateTimeSegment>) -> El>;
type RenderDateSeparator = Box<dyn Fn(&'static str) -> El>;
type RenderTimeSeparator = Box<dyn Fn(TimeSeparator) -> El>;
type RenderPickerButton = Box<dyn Fn(PickerButtonState<'_>) -> El>;
type MakeLegacyClose = Box<dyn FnOnce(String) -> LegacyCloseFn>;

/// Headless combined segmented local date and time field (`role="group"` containing
/// `role="spinbutton"` date and time parts) with zero default visual chrome.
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
    today: Option<DateValue>,
    first_day_of_week: Weekday,
    is_date_disabled: Option<DisabledDateFn>,
    placement: Placement,
    date_picker_open: bool,
    date_picker_controls: Option<String>,
    on_date_picker_toggle: Option<TxHandler>,
    label: Option<String>,
    description: Option<String>,
    invalid: bool,
    read_only: bool,
    disabled: bool,
    lens: Option<Lens<DateTimeFieldState>>,
    on_change: Option<ValueFn<DateTimeValue>>,
    on_commit: Option<ValueFn<DateTimeValue>>,
    on_focus_change: Option<BoolHandler>,
    on_key: Option<KeyHandler>,
    legacy_close: Option<MakeLegacyClose>,
    container: Option<El>,
    segments_container: Option<El>,
    leading: Option<El>,
    section_divider: Option<El>,
    render_segment: Option<RenderSegment>,
    render_date_separator: Option<RenderDateSeparator>,
    render_time_separator: Option<RenderTimeSeparator>,
    render_picker_button: Option<RenderPickerButton>,
}

impl DateTimeField {
    /// Creates a headless combined date-time field displaying `state`.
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
            today: None,
            first_day_of_week: Weekday::Sunday,
            is_date_disabled: None,
            placement: Placement::BottomStart,
            date_picker_open: false,
            date_picker_controls: None,
            on_date_picker_toggle: None,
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
            legacy_close: None,
            container: None,
            segments_container: None,
            leading: None,
            section_divider: None,
            render_segment: None,
            render_date_separator: None,
            render_time_separator: None,
            render_picker_button: None,
        }
    }

    /// Reference to the snapshot [`DateTimeFieldState`] passed to [`Self::new`].
    pub fn state_ref(&self) -> &DateTimeFieldState {
        &self.state
    }

    /// Whether the builder was explicitly marked invalid.
    pub fn is_marked_invalid(&self) -> bool {
        self.invalid
    }

    /// Whether a custom `on_date_picker_toggle` callback was attached.
    pub fn has_custom_picker_toggle(&self) -> bool {
        self.on_date_picker_toggle.is_some()
    }

    /// Sets an explicit key prefix for this field and its inner segments.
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

    /// Highlights `date` as today in the built-in calendar popover.
    pub fn today(mut self, date: DateValue) -> Self {
        self.today = Some(date);
        self
    }

    /// Sets the first weekday column in the built-in calendar popover.
    pub fn first_day_of_week(mut self, day: Weekday) -> Self {
        self.first_day_of_week = day;
        self
    }

    /// Marks matching dates as disabled in the built-in calendar popover.
    pub fn is_date_disabled(mut self, f: impl Fn(DateValue) -> bool + 'static) -> Self {
        self.is_date_disabled = Some(Rc::new(f));
        self
    }

    /// Placement of the built-in calendar popover (default [`Placement::BottomStart`]).
    pub fn placement(mut self, placement: Placement) -> Self {
        self.placement = placement;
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

    /// Reports whether an externally managed calendar popover is open (`aria-expanded`).
    pub fn date_picker_open(mut self, open: bool) -> Self {
        self.date_picker_open = open;
        self
    }

    /// Names an externally managed calendar popover's key for `aria-controls`.
    pub fn date_picker_controls(mut self, key: impl Into<String>) -> Self {
        self.date_picker_controls = Some(key.into());
        self
    }

    /// Displays a trailing calendar button (`role="button"`, `aria-haspopup="dialog"`) wired to `f`.
    pub fn on_date_picker_toggle<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.on_date_picker_toggle_handler(erase_tx(f)) }
    /// Installs a pre-erased [`TxHandler`] for the custom trailing calendar toggle button.
    pub fn on_date_picker_toggle_handler(mut self, handler: TxHandler) -> Self { self.on_date_picker_toggle = Some(handler); self }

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

    /// Keeps focus and navigation while refusing edits, stepping, and clearing.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Disables the field and strips all input and assistive handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Binds this field to its [`DateTimeFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut DateTimeFieldState + 'static,
    ) -> Self {
        let f = Rc::new(f);
        let f_close = Rc::clone(&f);
        self.lens = Some(erase_lens::<S, DateTimeFieldState>(move |s| f(s)));
        self.legacy_close = Some(Box::new(move |btn_key| {
            Rc::new(move |s, tx| {
                f_close(state_any::<S>(s)).close_picker();
                tx.focus(btn_key.clone(), true);
            })
        }));
        self
    }
    /// Installs a pre-erased [`Lens<DateTimeFieldState>`].
    pub fn on_edit_lens(mut self, lens: Lens<DateTimeFieldState>) -> Self { self.lens = Some(lens); self.legacy_close = None; self }
    /// Called whenever the accepted [`DateTimeValue`] changes.
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, Option<DateTimeValue>) + 'static) -> Self { self.on_change_tx(move |s: &mut S, v, _| f(s, v)) }
    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(self, f: impl Fn(&mut S, Option<DateTimeValue>, &mut Tx) + 'static) -> Self { self.on_change_handler(erase_notify(f)) }
    /// Installs a pre-erased change callback.
    pub fn on_change_handler(mut self, handler: Notify<Option<DateTimeValue>>) -> Self { self.on_change = Some(handler); self }
    /// Called when the user commits a value via Enter, blur, stepping, calendar pick, or assistive
    /// `SetValue`.
    pub fn on_commit<S: 'static>(self, f: impl Fn(&mut S, Option<DateTimeValue>) + 'static) -> Self { self.on_commit_tx(move |s: &mut S, v, _| f(s, v)) }
    /// [`Self::on_commit`] with access to [`Tx`].
    pub fn on_commit_tx<S: 'static>(self, f: impl Fn(&mut S, Option<DateTimeValue>, &mut Tx) + 'static) -> Self { self.on_commit_handler(erase_notify(f)) }
    /// Installs a pre-erased commit callback.
    pub fn on_commit_handler(mut self, handler: Notify<Option<DateTimeValue>>) -> Self { self.on_commit = Some(handler); self }
    /// Called with `true` when focus enters the field and `false` when focus leaves it.
    pub fn on_focus_change<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self { self.on_focus_change_handler(erase_bool(f)) }
    /// Installs a pre-erased [`BoolHandler`] for field focus-within changes.
    pub fn on_focus_change_handler(mut self, handler: BoolHandler) -> Self { self.on_focus_change = Some(handler); self }
    /// Intercepts keys while any segment inside the field has focus (`El::on_key`).
    pub fn on_key<S: 'static>(self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self { self.on_key_handler(erase_key(f)) }
    /// Installs a pre-erased [`KeyHandler`] for segment key interception.
    pub fn on_key_handler(mut self, handler: KeyHandler) -> Self { self.on_key = Some(handler); self }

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

    /// Custom divider element placed between the date and time sections.
    pub fn section_divider(mut self, divider: El) -> Self {
        self.section_divider = Some(divider);
        self
    }

    /// Render-prop slot invoked for every visible [`DateTimeSegment`].
    pub fn render_segment(
        mut self,
        render: impl Fn(SegmentState<'_, DateTimeSegment>) -> El + 'static,
    ) -> Self {
        self.render_segment = Some(Box::new(render));
        self
    }

    /// Render-prop slot invoked for separators between date segments (`"-"` or `"/"`).
    pub fn render_date_separator(mut self, render: impl Fn(&'static str) -> El + 'static) -> Self {
        self.render_date_separator = Some(Box::new(render));
        self
    }

    /// Render-prop slot invoked for separators between time segments.
    pub fn render_time_separator(mut self, render: impl Fn(TimeSeparator) -> El + 'static) -> Self {
        self.render_time_separator = Some(Box::new(render));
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

    /// Builds the combined date-time field without a built-in calendar popover.
    pub fn build(self) -> El {
        self.build_parts(false).0
    }

    /// Builds the combined date-time field and mounts its built-in unstyled calendar
    /// [`Popover`](crate::Popover) into `layer` when open.
    pub fn build_with_picker(self, layer: &mut Vec<El>) -> El {
        let (field_el, popover) = self.build_parts(true);
        match popover {
            Some(pop) => pop.build_popover(field_el, None, layer),
            None => field_el,
        }
    }

    /// Builds the field [`El`] and (when `with_picker` is true and no custom
    /// [`Self::on_date_picker_toggle`] is set) returns its pre-wired [`DatePickerPopover`].
    pub fn build_parts(self, with_picker: bool) -> (El, Option<DatePickerPopover>) {
        let disabled = self.disabled;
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
        let prefix = self.key.clone().unwrap_or_else(|| format!("datetime-{}", self.state.id));
        let built_in_picker = with_picker && self.on_date_picker_toggle.is_none();
        let has_picker = built_in_picker || self.on_date_picker_toggle.is_some();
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
                let lens = self.lens.as_ref()?;
                Some(DateTimeWiring {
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

        let make_seg = |seg: DateTimeSegment| {
            let fmt = self.state.format_segment(seg, &spec);
            let active = !disabled && self.state.phase.active_segment() == Some(seg);
            let key = seg_key(&prefix, seg.key_suffix());
            let visual = match &self.render_segment {
                Some(f) => f(SegmentState {
                    segment: seg,
                    key: &key,
                    label: seg.label(),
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
            let decorated = decorate_segment(
                visual,
                key,
                seg.label(),
                fmt.a11y_value,
                fmt.range,
                show_invalid,
                self.read_only,
                disabled,
            );
            match &wire {
                Some(w) => w.bind_segment(decorated, seg),
                None if !disabled => match &self.on_key {
                    Some(hook) => decorated.on_key_handler(hook.clone()),
                    None => decorated,
                },
                None => decorated,
            }
        };

        let mut seg_row = self.segments_container.unwrap_or_else(row);
        if seg_row.key_ref().is_none() {
            seg_row = seg_row.key("segments");
        }
        for (idx, dseg) in date_segments(spec.order).into_iter().enumerate() {
            if idx > 0 {
                let glyph = spec.order.separator();
                let sep_el = match &self.render_date_separator {
                    Some(f) => f(glyph),
                    None => text(glyph).unselectable().a11y_hidden(),
                };
                seg_row = seg_row.child(sep_el);
            }
            seg_row = seg_row.child(make_seg(DateTimeSegment::Date(dseg)));
        }
        seg_row = seg_row
            .child(self.section_divider.unwrap_or_else(|| el().key("divider").a11y_hidden()));
        for (idx, tseg) in
            time_segments(spec.time.cycle, spec.time.show_seconds).into_iter().enumerate()
        {
            if idx > 0 {
                let kind = match tseg {
                    TimeSegment::Minute | TimeSegment::Second => Some(TimeSeparator::Colon),
                    TimeSegment::Period => Some(TimeSeparator::Space),
                    TimeSegment::Hour => None,
                };
                if let Some(k) = kind {
                    let sep_el = match &self.render_time_separator {
                        Some(f) => f(k),
                        None => match k {
                            TimeSeparator::Colon => text(":").unselectable().a11y_hidden(),
                            TimeSeparator::Space => el().a11y_hidden(),
                        },
                    };
                    seg_row = seg_row.child(sep_el);
                }
            }
            seg_row = seg_row.child(make_seg(DateTimeSegment::Time(tseg)));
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

        let min_date = spec.min.map(DateTimeValue::date);
        let max_date = spec.max.map(DateTimeValue::date);
        if has_picker {
            let picker_disabled = disabled || self.read_only;
            let controls = if built_in_picker {
                Some(content_key(&popover_key))
            } else {
                self.date_picker_controls.filter(|s| !s.is_empty())
            };
            let visual = match &self.render_picker_button {
                Some(f) => f(PickerButtonState {
                    key: &picker_btn_key,
                    open: picker_open,
                    disabled: picker_disabled,
                    controls: controls.as_deref(),
                }),
                None => row().child(text("...").unselectable().a11y_hidden()),
            };
            let mut btn = decorate_picker_button(
                visual,
                picker_btn_key.clone(),
                picker_open,
                controls,
                picker_disabled,
            );
            let toggle = self.on_date_picker_toggle.or_else(|| {
                wire.as_ref().map(|w| {
                    let (lens, cal, bk, today) = (
                        Rc::clone(&w.lens),
                        calendar_key.clone(),
                        picker_btn_key.clone(),
                        self.today,
                    );
                    TxHandler::from_erased(move |s, tx| {
                        let st = lens(s);
                        if st.is_picker_open() {
                            st.close_picker();
                            tx.focus(bk.clone(), true);
                        } else {
                            let anchor = st.popover.open(st.date(), today, min_date, max_date);
                            tx.focus(day_key(&cal, anchor), true);
                        }
                    })
                })
            });
            if !picker_disabled && let Some(toggle) = toggle {
                btn = btn.on_press_handler(toggle);
            }
            box_el = box_el.child(btn);
        }

        if let Some(w) = &wire {
            box_el = w.bind_container(box_el, self.on_focus_change);
        } else if !disabled && let Some(cb) = self.on_focus_change {
            box_el = box_el.on_focus_within_change_handler(cb);
        }

        if !built_in_picker {
            return (box_el, None);
        }

        let popover_label = self.label.unwrap_or_else(|| "Choose date".to_owned());
        let on_close = wire.as_ref().map(|w| {
            let (lens, bk) = (Rc::clone(&w.lens), picker_btn_key.clone());
            TxHandler::from_erased(move |s, tx| {
                lens(s).close_picker();
                tx.focus(bk.clone(), true);
            })
        });
        let on_close_any = wire.as_ref().and_then(|_| self.legacy_close.map(|m| m(picker_btn_key.clone())));
        let picker = (picker_open).then(|| self.state.picker()).flatten().map(|picker_state| {
            match &wire {
                Some(w) => {
                    let lens = Rc::clone(&w.lens);
                    let lens_opt: OptionalLens<DatePickerState> =
                        Rc::new(pin_opt_lens(move |s| lens(s).picker_mut()));
                    let (lens_s, on_change, on_commit, bk_s) = (
                        Rc::clone(&w.lens),
                        w.on_change.clone(),
                        w.on_commit.clone(),
                        picker_btn_key.clone(),
                    );
                    let on_select =
                        Rc::new(move |mut s: rune::StateAccess<'_>, picked: DateValue, tx: &mut Tx| {
                            let st = lens_s(s.reborrow());
                            let prev = st.value();
                            st.set_date(Some(picked));
                            if spec.is_bounded() && let Some(dt) = st.assembled(&spec) {
                                let clamped = spec.clamp(dt);
                                st.sync_slots_from(clamped);
                                st.set_value(Some(clamped));
                            }
                            let next = st.value();
                            st.close_picker();
                            tx.focus(bk_s.clone(), true);
                            if next != prev && let Some(cb) = &on_change { cb(s.reborrow(), next, tx); }
                            if let Some(cb) = &on_commit { cb(s, next, tx); }
                        });
                    let (lens_e, bk_e) = (Rc::clone(&w.lens), picker_btn_key.clone());
                    let on_escape = TxHandler::from_erased(move |s, tx| {
                        lens_e(s).close_picker();
                        tx.focus(bk_e.clone(), true);
                    });
                    DatePicker::with_erased(
                        picker_state,
                        DatePickerEmbed {
                            key: calendar_key.clone(),
                            label: Some(popover_label.clone()),
                            today: self.today,
                            min: min_date,
                            max: max_date,
                            first_day_of_week: self.first_day_of_week,
                            is_disabled: self.is_date_disabled,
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
                        min: min_date,
                        max: max_date,
                        first_day_of_week: self.first_day_of_week,
                        is_disabled: self.is_date_disabled,
                        lens: None,
                        on_select: None,
                        on_escape: None,
                    },
                ),
            }
        });

        let pop = DatePickerPopover::new(
            popover_key,
            calendar_key,
            picker_btn_key,
            popover_label,
            self.placement,
            picker_open,
            on_close,
            on_close_any,
            picker,
        );
        (box_el, Some(pop))
    }
}

