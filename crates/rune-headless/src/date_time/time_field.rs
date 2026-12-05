//! Headless segmented local time field ([`TimeField`]) primitive (`role="group"` containing
//! `role="spinbutton"` segments) with zero default visual chrome.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{El, KeyEvent, Tx, el, row, text};

use super::bind::{
    Bind, Erased, FocusFn, KeyFn, LensFn, ValueFn, erase_lens, notify, notify_change, state, typed,
};
use super::keys::{SegmentOps, handle_segment_key};
use super::machine::{
    SegmentEditEvent, SegmentEditPhase, SegmentState, TimeSegment, TimeSeparator, TimeSpec,
    apply_no_effect, decorate_segment, seg_key, step_segment_phase, time_segments,
};
use super::time_state::TimeFieldState;
use super::value::{HourCycle, TimeValue};
use crate::nonblank;

type RenderSegment = Box<dyn Fn(SegmentState<'_, TimeSegment>) -> El>;
type RenderSeparator = Box<dyn Fn(TimeSeparator) -> El>;

/// Headless segmented local time field (`role="group"` containing `role="spinbutton"` parts) with
/// zero default visual chrome.
pub struct TimeField {
    state: TimeFieldState,
    key: Option<String>,
    cycle: HourCycle,
    show_seconds: bool,
    minute_step: u8,
    second_step: u8,
    min: Option<TimeValue>,
    max: Option<TimeValue>,
    allow_empty: bool,
    label: Option<String>,
    description: Option<String>,
    invalid: bool,
    read_only: bool,
    disabled: bool,
    lens: Option<LensFn<TimeFieldState>>,
    on_change: Option<ValueFn<TimeValue>>,
    on_commit: Option<ValueFn<TimeValue>>,
    on_focus_change: Option<FocusFn>,
    on_key: Option<KeyFn>,
    bind: Option<Rc<dyn Bind>>,
    container: Option<El>,
    segments_container: Option<El>,
    leading: Option<El>,
    trailing: Option<El>,
    render_segment: Option<RenderSegment>,
    render_separator: Option<RenderSeparator>,
}

impl TimeField {
    /// Creates a headless time field displaying `state` (defaults to [`HourCycle::H24`], minute
    /// precision, `allow_empty(true)`).
    pub fn new(state: &TimeFieldState) -> TimeField {
        TimeField {
            state: state.clone(),
            key: None,
            cycle: HourCycle::H24,
            show_seconds: false,
            minute_step: 1,
            second_step: 1,
            min: None,
            max: None,
            allow_empty: true,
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
            trailing: None,
            render_segment: None,
            render_separator: None,
        }
    }

    /// Reference to the snapshot [`TimeFieldState`] passed to [`Self::new`].
    pub fn state_ref(&self) -> &TimeFieldState {
        &self.state
    }

    /// Whether the builder was explicitly marked invalid.
    pub fn is_marked_invalid(&self) -> bool {
        self.invalid
    }

    /// Sets an explicit key prefix (`"{key}-hour"`, `"{key}-minute"`, `"{key}-second"`,
    /// `"{key}-period"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Sets the 12-hour or 24-hour display and entry cycle (default [`HourCycle::H24`]).
    pub fn hour_cycle(mut self, cycle: HourCycle) -> Self {
        self.cycle = cycle;
        self
    }

    /// Shorthand for selecting 12-hour (`true`) vs 24-hour (`false`) mode.
    pub fn hour_12(mut self, use_12_hour: bool) -> Self {
        self.cycle = if use_12_hour { HourCycle::H12 } else { HourCycle::H24 };
        self
    }

    /// Shows or hides the seconds segment (`HH:MM:SS`). Default `false`.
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

    /// Sets the inclusive minimum valid time.
    pub fn min(mut self, min: TimeValue) -> Self {
        self.min = Some(min);
        self
    }

    /// Sets the inclusive maximum valid time.
    pub fn max(mut self, max: TimeValue) -> Self {
        self.max = Some(max);
        self
    }

    /// Sets both inclusive minimum and maximum time bounds.
    pub fn range(mut self, range: RangeInclusive<TimeValue>) -> Self {
        self.min = Some(*range.start());
        self.max = Some(*range.end());
        self
    }

    /// Whether clearing a segment produces `None` (default `true`).
    pub fn allow_empty(mut self, allow: bool) -> Self {
        self.allow_empty = allow;
        self
    }

    /// Accessible name for the `role="group"` container.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description for the `role="group"` container.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = nonblank(description);
        self
    }

    /// Marks the field invalid in addition to internal out-of-range validation.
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

    /// Binds this field to its [`TimeFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut TimeFieldState + 'static,
    ) -> Self {
        self.lens = Some(erase_lens::<S, TimeFieldState>(f));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called whenever the accepted [`TimeValue`] changes.
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, Option<TimeValue>) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<TimeValue>, &mut Tx) + 'static,
    ) -> Self {
        self.on_change =
            Some(Rc::new(move |s: &mut Erased, v, tx: &mut Tx| f(state::<S>(s), v, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called when the user commits a value via Enter, blur, stepping, or assistive `SetValue`.
    pub fn on_commit<S: 'static>(self, f: impl Fn(&mut S, Option<TimeValue>) + 'static) -> Self {
        self.on_commit_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_commit`] with access to [`Tx`].
    pub fn on_commit_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<TimeValue>, &mut Tx) + 'static,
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

    /// Optional trailing slot placed after the segments row.
    pub fn trailing(mut self, trailing: El) -> Self {
        self.trailing = Some(trailing);
        self
    }

    /// Render-prop slot invoked for every visible [`TimeSegment`].
    pub fn render_segment(
        mut self,
        render: impl Fn(SegmentState<'_, TimeSegment>) -> El + 'static,
    ) -> Self {
        self.render_segment = Some(Box::new(render));
        self
    }

    /// Render-prop slot invoked for separators between adjacent segments.
    pub fn render_separator(mut self, render: impl Fn(TimeSeparator) -> El + 'static) -> Self {
        self.render_separator = Some(Box::new(render));
        self
    }

    /// Builds the headless time field [`El`] with `role="group"` and `role="spinbutton"` parts.
    pub fn build(self) -> El {
        let disabled = self.disabled;
        let spec = TimeSpec::normalized(
            self.cycle,
            self.show_seconds,
            self.minute_step,
            self.second_step,
            self.min,
            self.max,
            self.allow_empty,
        );
        let show_invalid = (self.invalid || self.state.is_invalid()) && !disabled;
        let prefix = self.key.clone().unwrap_or_else(|| format!("time-{}", self.state.id));
        let segments = time_segments(spec.cycle, spec.show_seconds);

        let wire = (!disabled)
            .then(|| {
                let bind = self.bind.as_ref()?;
                let lens = self.lens.as_ref()?;
                Some(TimeWiring {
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

        let mut seg_row = self.segments_container.unwrap_or_else(row);
        if seg_row.key_ref().is_none() {
            seg_row = seg_row.key("segments");
        }
        for (idx, &seg) in segments.iter().enumerate() {
            if idx > 0 {
                let sep = match seg {
                    TimeSegment::Minute | TimeSegment::Second => Some(TimeSeparator::Colon),
                    TimeSegment::Period => Some(TimeSeparator::Space),
                    TimeSegment::Hour => None,
                };
                if let Some(kind) = sep {
                    let sep_el = match &self.render_separator {
                        Some(f) => f(kind),
                        None => match kind {
                            TimeSeparator::Colon => text(":").unselectable().a11y_hidden(),
                            TimeSeparator::Space => el().a11y_hidden(),
                        },
                    };
                    seg_row = seg_row.child(sep_el);
                }
            }
            let fmt = self.state.format_segment(seg, spec.cycle, self.state.phase.typing_for(seg));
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
            let mut seg_el = decorate_segment(
                visual,
                key,
                seg.label(),
                fmt.a11y_value,
                fmt.range,
                show_invalid,
                self.read_only,
                disabled,
            );
            if let Some(w) = &wire {
                seg_el = w.bind_segment(seg_el, seg);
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
        if let Some(label) = self.label {
            box_el = box_el.label(label);
        }
        if let Some(desc) = self.description {
            box_el = box_el.description(desc);
        }
        if let Some(leading) = self.leading {
            box_el = box_el.child(leading);
        }
        box_el = box_el.child(seg_row);
        if let Some(trailing) = self.trailing {
            box_el = box_el.child(trailing);
        }
        if let Some(w) = &wire {
            box_el = w.bind_container(box_el, self.on_focus_change);
        }
        box_el
    }
}

struct TimeWiring {
    bind: Rc<dyn Bind>,
    lens: LensFn<TimeFieldState>,
    on_change: Option<ValueFn<TimeValue>>,
    on_commit: Option<ValueFn<TimeValue>>,
    on_key: Option<KeyFn>,
    spec: TimeSpec,
    prefix: Rc<str>,
    read_only: bool,
}

impl TimeWiring {
    fn bind_container(&self, mut e: El, on_focus_change: Option<FocusFn>) -> El {
        let first_key = seg_key(&self.prefix, TimeSegment::Hour.key_suffix());
        let (lens, prefix) = (Rc::clone(&self.lens), Rc::clone(&self.prefix));
        e = self
            .bind
            .press(
                e.hit(),
                Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                    let target = lens(s)
                        .phase
                        .active_segment()
                        .map(|seg| seg_key(&prefix, seg.key_suffix()))
                        .unwrap_or_else(|| first_key.clone());
                    tx.focus(target, false);
                }),
            )
            .role("group");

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
                    let effects =
                        step_segment_phase(&mut lens(s).phase, SegmentEditEvent::FieldBlurred);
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

    fn bind_segment(&self, mut e: El, seg: TimeSegment) -> El {
        let lens = Rc::clone(&self.lens);
        e = self.bind.focus_change(
            e,
            Rc::new(move |s: &mut Erased, focused: bool, _tx: &mut Tx| {
                let ev = if focused {
                    SegmentEditEvent::SegmentFocused(seg)
                } else {
                    SegmentEditEvent::SegmentBlurred(seg)
                };
                apply_no_effect(&mut lens(s).phase, ev);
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
                let mut ops = TimeOps {
                    s,
                    lens: &lens,
                    on_change: &on_change,
                    on_commit: &on_commit,
                    spec: &spec,
                    prefix: &prefix,
                    read_only,
                };
                handle_segment_key(&mut ops, ev, tx, seg)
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

            if seg != TimeSegment::Period {
                let (lens, on_change, on_commit, spec) = (
                    Rc::clone(&self.lens),
                    self.on_change.clone(),
                    self.on_commit.clone(),
                    self.spec,
                );
                e = self.bind.set_value(
                    e,
                    Rc::new(move |s: &mut Erased, target: f64, tx: &mut Tx| {
                        if let Some((changed, committed)) =
                            lens(s).apply_a11y_set(seg, target, &spec)
                        {
                            notify(s, tx, changed, committed, &on_change, &on_commit);
                        }
                    }),
                );
            }
        }

        e
    }
}

struct TimeOps<'a> {
    s: &'a mut Erased,
    lens: &'a LensFn<TimeFieldState>,
    on_change: &'a Option<ValueFn<TimeValue>>,
    on_commit: &'a Option<ValueFn<TimeValue>>,
    spec: &'a TimeSpec,
    prefix: &'a str,
    read_only: bool,
}

impl SegmentOps for TimeOps<'_> {
    type Seg = TimeSegment;

    fn segments(&self) -> Vec<TimeSegment> {
        time_segments(self.spec.cycle, self.spec.show_seconds)
    }

    fn prefix(&self) -> &str {
        self.prefix
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn phase(&mut self) -> &mut SegmentEditPhase<TimeSegment> {
        &mut (self.lens)(self.s).phase
    }

    fn step_segment(&mut self, seg: TimeSegment, delta: i32, tx: &mut Tx) {
        let (changed, committed) = (self.lens)(self.s).apply_step_and_clamp(seg, delta, self.spec);
        notify(self.s, tx, changed, committed, self.on_change, self.on_commit);
    }

    fn limit_segment(&mut self, seg: TimeSegment, to_max: bool, tx: &mut Tx) {
        let (changed, committed) =
            (self.lens)(self.s).apply_limit_and_clamp(seg, to_max, self.spec);
        notify(self.s, tx, changed, committed, self.on_change, self.on_commit);
    }

    fn clear_segment(&mut self, seg: TimeSegment, tx: &mut Tx) {
        let st = (self.lens)(self.s);
        apply_no_effect(&mut st.phase, SegmentEditEvent::Settled(seg));
        st.clear_segment(seg, self.spec.allow_empty, self.spec.cycle);
        let changed = st.sync_after_edit(self.spec);
        notify_change(self.s, tx, changed, self.on_change);
    }

    fn commit(&mut self, tx: &mut Tx) {
        let (changed, committed) = (self.lens)(self.s).commit(self.spec);
        notify(self.s, tx, changed, committed, self.on_change, self.on_commit);
    }

    fn is_separator(&self, _seg: TimeSegment, text: &str) -> bool {
        text == ":"
    }

    fn digit_bounds(&mut self, seg: TimeSegment) -> Option<(u8, u32, u32, bool)> {
        Some(match (seg, self.spec.cycle) {
            (TimeSegment::Hour, HourCycle::H24) => (2, 0, 23, false),
            (TimeSegment::Hour, HourCycle::H12) => (2, 1, 12, true),
            (TimeSegment::Minute | TimeSegment::Second, _) => (2, 0, 59, false),
            (TimeSegment::Period, _) => return None,
        })
    }

    fn apply_digit(&mut self, seg: TimeSegment, value: u32, advance: bool, tx: &mut Tx) {
        (self.lens)(self.s).apply_segment_number(seg, value, self.spec.cycle);
        let changed = (self.lens)(self.s).sync_after_edit(self.spec);
        notify_change(self.s, tx, changed, self.on_change);
        if advance {
            self.focus_neighbor(seg, 1, tx);
        }
    }

    fn period_text(&mut self, seg: TimeSegment, text: &str, tx: &mut Tx) -> bool {
        if seg != TimeSegment::Period {
            return false;
        }
        let next_pm = match text.chars().next() {
            Some('a' | 'A') => Some(false),
            Some('p' | 'P') => Some(true),
            Some(' ') => Some(!(self.lens)(self.s).pm_raw().unwrap_or(false)),
            _ => None,
        };
        let Some(pm) = next_pm else {
            return false;
        };
        let st = (self.lens)(self.s);
        apply_no_effect(&mut st.phase, SegmentEditEvent::Settled(seg));
        st.set_period(pm);
        if self.spec.is_bounded() && let Some(t) = st.assembled(self.spec) {
            let clamped = self.spec.clamp(t);
            st.hour = Some(clamped.hour());
            st.minute = Some(clamped.minute());
            st.second = Some(clamped.second());
            st.pm = Some(clamped.is_pm());
        }
        let changed = st.sync_after_edit(self.spec);
        notify_change(self.s, tx, changed, self.on_change);
        true
    }
}
