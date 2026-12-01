//! Combined segmented local date and time field ([`DateTimeField`]), composing date segments
//! with [`TimeFieldState`](super::TimeFieldState) in one field shell and exposing a trailing
//! calendar trigger hook so a date-picker popover plugs straight in.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{Direction, El, HasPopup, Key, KeyEvent, TextStyle, Tx, el, icon, row};

use super::DateTimeFieldState;
use super::bind::{Bind, Erased, FocusFn, KeyFn, LensFn, TxFn, ValueFn, erase_lens, state, typed};
use super::machine::{
    DateSegment, DateTimeSegment, DateTimeSpec, EditEffect, EditEvent, TimeSegment, TimeSpec,
    date_segments, date_time_segments, neighbor, step, time_segments,
};
use super::segment_ui::{
    SegmentProps, build_segment, field_colors_and_height, leading_icon, seg_key, section_divider,
    separator,
};
use super::value::{DateOrder, DateTimeValue, HourCycle, MAX_YEAR, MIN_YEAR};
use crate::controls::text_input::field_shell;
use crate::{Kit, State, glyphs};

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
        let has_picker = self.on_date_picker_toggle.is_some();
        let show_leading = self.leading_icon.unwrap_or(!has_picker);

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
        if let Some(label) = self.label.filter(|l| !l.trim().is_empty()) {
            box_el = box_el.label(label);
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

        if let Some(toggle) = self.on_date_picker_toggle {
            let btn_side = (height - 6.0).clamp(18.0, 24.0);
            let picker_disabled = disabled || self.read_only;
            let icon_color = if picker_disabled { k.c.icon_faint } else { k.c.icon_muted };
            let mut btn = row()
                .key(seg_key(&prefix, "picker"))
                .role("button")
                .label("Choose date")
                .has_popup(HasPopup::Dialog)
                .expanded(self.date_picker_open)
                .size(btn_side, btn_side)
                .center()
                .radius(k.radius.sm)
                .child(icon(&glyphs::CALENDAR, 14.0).color(icon_color))
                .disabled(picker_disabled);
            if let Some(ctrl) = self.date_picker_controls.filter(|s| !s.is_empty()) {
                btn = btn.controls(ctrl);
            }
            if !picker_disabled {
                btn = k.interactive(btn.focusable(true).hit());
                if let Some(bind) = &self.bind {
                    btn = bind.press(btn, toggle);
                }
            }
            box_el = box_el.child(btn);
        }

        if let Some(w) = &wire {
            box_el = w.bind_container(box_el, self.on_focus_change);
        }

        field_shell(k, box_el, self.plain, self.visual_state, show_invalid, self.state.is_focused())
    }
}

struct DateTimeWiring {
    bind: Rc<dyn Bind>,
    lens: LensFn<DateTimeFieldState>,
    on_change: Option<ValueFn<DateTimeValue>>,
    on_commit: Option<ValueFn<DateTimeValue>>,
    on_key: Option<KeyFn>,
    spec: DateTimeSpec,
    prefix: Rc<str>,
    read_only: bool,
}

fn notify(
    s: &mut Erased,
    tx: &mut Tx,
    changed: Option<Option<DateTimeValue>>,
    committed: Option<DateTimeValue>,
    on_change: &Option<ValueFn<DateTimeValue>>,
    on_commit: &Option<ValueFn<DateTimeValue>>,
) {
    if let Some(v) = changed && let Some(cb) = on_change {
        cb(s, v, tx);
    }
    if let Some(cb) = on_commit {
        cb(s, committed, tx);
    }
}
impl DateTimeWiring {
    fn bind_container(&self, mut e: El, on_focus_change: Option<FocusFn>) -> El {
        let first_seg = DateTimeSegment::Date(date_segments(self.spec.order)[0]);
        let first_key = seg_key(&self.prefix, first_seg.key_suffix());
        let (lens, prefix) = (Rc::clone(&self.lens), Rc::clone(&self.prefix));
        e = self.bind.press(
            e.hit(),
            Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                let target = lens(s)
                    .phase
                    .active_segment()
                    .map(|seg| seg_key(&prefix, seg.key_suffix()))
                    .unwrap_or_else(|| first_key.clone());
                tx.focus(target, false);
            }),
        ).role("group");

        let (lens, on_change, on_commit, spec, read_only) = (
            Rc::clone(&self.lens),
            self.on_change.clone(),
            self.on_commit.clone(),
            self.spec,
            self.read_only,
        );
        self.bind.focus_within_change(
            e,
            Rc::new(move |s: &mut Erased, within: bool, tx: &mut Tx| {
                if !within {
                    let effects = step(&mut lens(s).phase, EditEvent::FieldBlurred);
                    if !read_only && !effects.is_empty() {
                        let (changed, committed) = lens(s).commit(&spec);
                        notify(s, tx, changed, committed, &on_change, &on_commit);
                    }
                }
                if let Some(cb) = &on_focus_change {
                    cb(s, within, tx);
                }
            }),
        )
    }

    fn bind_segment(&self, mut e: El, seg: DateTimeSegment) -> El {
        let lens = Rc::clone(&self.lens);
        e = self.bind.focus_change(
            e,
            Rc::new(move |s: &mut Erased, focused: bool, _tx: &mut Tx| {
                let ev = if focused { EditEvent::SegmentFocused(seg) } else { EditEvent::SegmentBlurred(seg) };
                let _ = step(&mut lens(s).phase, ev);
            }),
        );



        let (lens, on_change, on_commit, on_key, spec, prefix, read_only) = (
            Rc::clone(&self.lens),
            self.on_change.clone(),
            self.on_commit.clone(),
            self.on_key.clone(),
            self.spec,
            Rc::clone(&self.prefix),
            self.read_only,
        );
        e = self.bind.key(
            e,
            Rc::new(move |s: &mut Erased, ev: &KeyEvent, tx: &mut Tx| {
                if let Some(hook) = &on_key && hook(s, ev, tx) {
                    return true;
                }
                handle_date_time_key(s, ev, tx, seg, &lens, &on_change, &on_commit, &spec, &prefix, read_only)
            }),
        );

        if !self.read_only {
            let (lens, on_change, on_commit, spec) = (
                Rc::clone(&self.lens),
                self.on_change.clone(),
                self.on_commit.clone(),
                self.spec,
            );
            e = self.bind.step(
                e,
                Rc::new(move |s: &mut Erased, delta: i32, tx: &mut Tx| {
                    let (changed, committed) = lens(s).apply_step_and_clamp(seg, delta, &spec);
                    notify(s, tx, changed, committed, &on_change, &on_commit);
                }),
            );

            let (lens, on_change, on_commit, spec) = (
                Rc::clone(&self.lens),
                self.on_change.clone(),
                self.on_commit.clone(),
                self.spec,
            );
            e = self.bind.step_limit(
                e,
                Rc::new(move |s: &mut Erased, to_max: bool, tx: &mut Tx| {
                    let (changed, committed) = lens(s).apply_limit_and_clamp(seg, to_max, &spec);
                    notify(s, tx, changed, committed, &on_change, &on_commit);
                }),
            );

            if seg != DateTimeSegment::Time(TimeSegment::Period) {
                let (lens, on_change, on_commit, spec) = (
                    Rc::clone(&self.lens),
                    self.on_change.clone(),
                    self.on_commit.clone(),
                    self.spec,
                );
                e = self.bind.set_value(
                    e,
                    Rc::new(move |s: &mut Erased, target: f64, tx: &mut Tx| {
                        if let Some((changed, committed)) = lens(s).apply_a11y_set(seg, target, &spec) {
                            notify(s, tx, changed, committed, &on_change, &on_commit);
                        }
                    }),
                );
            }
        }

        e
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_date_time_key(
    s: &mut Erased,
    ev: &KeyEvent,
    tx: &mut Tx,
    seg: DateTimeSegment,
    lens: &LensFn<DateTimeFieldState>,
    on_change: &Option<ValueFn<DateTimeValue>>,
    on_commit: &Option<ValueFn<DateTimeValue>>,
    spec: &DateTimeSpec,
    prefix: &str,
    read_only: bool,
) -> bool {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return false;
    }
    let segs = date_time_segments(spec.order, spec.time.cycle, spec.time.show_seconds);
    let rtl = tx.key_direction() == Direction::Rtl;
    match &ev.key {
        Key::Left => {
            let offset = if rtl { 1 } else { -1 };
            if let Some(next) = neighbor(&segs, seg, offset) {
                tx.focus(seg_key(prefix, next.key_suffix()), true);
            }
            true
        }
        Key::Right => {
            let offset = if rtl { -1 } else { 1 };
            if let Some(next) = neighbor(&segs, seg, offset) {
                tx.focus(seg_key(prefix, next.key_suffix()), true);
            }
            true
        }
        Key::Up | Key::Down | Key::PageUp | Key::PageDown => {
            if read_only {
                return true;
            }
            let delta = match ev.key {
                Key::Up => 1,
                Key::Down => -1,
                Key::PageUp => 10,
                Key::PageDown => -10,
                _ => 0,
            };
            let (changed, committed) = lens(s).apply_step_and_clamp(seg, delta, spec);
            notify(s, tx, changed, committed, on_change, on_commit);
            true
        }
        Key::Home | Key::End => {
            if read_only {
                return true;
            }
            let (changed, committed) = lens(s).apply_limit_and_clamp(seg, ev.key == Key::End, spec);
            notify(s, tx, changed, committed, on_change, on_commit);
            true
        }
        Key::Backspace | Key::Delete => {
            if read_only {
                return true;
            }
            let st = lens(s);
            let _ = step(&mut st.phase, EditEvent::Settled(seg));
            st.clear_segment(seg, spec);
            let changed = st.sync_after_edit(spec);
            if let Some(v) = changed && let Some(cb) = on_change {
                cb(s, v, tx);
            }
            true
        }
        Key::Enter => {
            if read_only {
                return false;
            }
            let (changed, committed) = lens(s).commit(spec);
            notify(s, tx, changed, committed, on_change, on_commit);
            true
        }
        Key::Text(txt) => {
            let is_sep = matches!((seg, txt.as_str()), (DateTimeSegment::Date(_), "-" | "/" | " ") | (DateTimeSegment::Time(_), ":"));
            if is_sep {
                if let Some(next) = neighbor(&segs, seg, 1) {
                    tx.focus(seg_key(prefix, next.key_suffix()), true);
                }
                return true;
            }
            if read_only {
                return false;
            }
            if seg == DateTimeSegment::Time(TimeSegment::Period) {
                let ch = txt.chars().next();
                let next_pm = match ch {
                    Some('a' | 'A') => Some(false),
                    Some('p' | 'P') => Some(true),
                    Some(' ') => Some(!lens(s).time.pm_raw().unwrap_or(false)),
                    _ => None,
                };
                if let Some(pm) = next_pm {
                    let st = lens(s);
                    let _ = step(&mut st.phase, EditEvent::Settled(seg));
                    st.time.set_period(pm);
                    if spec.is_bounded() && let Some(dt) = st.assembled(spec) {
                        let clamped = spec.clamp(dt);
                        st.sync_slots_from(clamped);
                    }
                    let changed = st.sync_after_edit(spec);
                    if let Some(v) = changed && let Some(cb) = on_change {
                        cb(s, v, tx);
                    }
                    return true;
                }
                return false;
            }
            let Some(digit) = txt.chars().next().filter(|c| txt.len() == 1 && c.is_ascii_digit()).and_then(|c| c.to_digit(10)) else {
                return false;
            };
            let (max_digits, min, max, zero_to_max) = match seg {
                DateTimeSegment::Date(DateSegment::Year) => (4, MIN_YEAR as u32, MAX_YEAR as u32, false),
                DateTimeSegment::Date(DateSegment::Month) => (2, 1, 12, false),
                DateTimeSegment::Date(DateSegment::Day) => (2, 1, u32::from(lens(s).max_day_for_current()), false),
                DateTimeSegment::Time(TimeSegment::Hour) => match spec.time.cycle {
                    HourCycle::H24 => (2, 0, 23, false),
                    HourCycle::H12 => (2, 1, 12, true),
                },
                DateTimeSegment::Time(TimeSegment::Minute | TimeSegment::Second) => (2, 0, 59, false),
                DateTimeSegment::Time(TimeSegment::Period) => unreachable!(),
            };
            let effects = step(
                &mut lens(s).phase,
                EditEvent::Digit { segment: seg, digit, max_digits, min, max, zero_to_max },
            );
            for eff in effects {
                if let EditEffect::ApplyDigit { segment, value, advance } = eff {
                    lens(s).apply_segment_number(segment, value, spec);
                    let changed = lens(s).sync_after_edit(spec);
                    if let Some(v) = changed && let Some(cb) = on_change {
                        cb(s, v, tx);
                    }
                    if advance && let Some(next) = neighbor(&segs, segment, 1) {
                        tx.focus(seg_key(prefix, next.key_suffix()), true);
                    }
                }
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "date_time_tests.rs"]
mod tests;
