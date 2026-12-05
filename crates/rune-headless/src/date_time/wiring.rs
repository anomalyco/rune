//! Type-erased event wiring and keyboard handlers for headless
//! [`DateField`](super::DateField) and [`DateTimeField`](super::DateTimeField).

use std::rc::Rc;

use rune::{El, KeyEvent, Tx};

use super::bind::{Bind, Erased, FocusFn, KeyFn, LensFn, ValueFn, notify, notify_change};
use super::calendar::day_key;
use super::date_state::DateFieldState;
use super::dt_state::DateTimeFieldState;
use super::keys::{SegmentOps, handle_segment_key};
use super::machine::{
    DateSegment, DateSpec, DateTimeSegment, DateTimeSpec, SegmentEditEvent, SegmentEditPhase,
    TimeSegment, apply_no_effect, date_segments, date_time_segments, seg_key, step_segment_phase,
};
use super::value::{DateTimeValue, DateValue, HourCycle, MAX_YEAR, MIN_YEAR};

pub(super) struct DateWiring {
    pub(super) bind: Rc<dyn Bind>,
    pub(super) lens: LensFn<DateFieldState>,
    pub(super) on_change: Option<ValueFn<DateValue>>,
    pub(super) on_commit: Option<ValueFn<DateValue>>,
    pub(super) on_key: Option<KeyFn>,
    pub(super) spec: DateSpec,
    pub(super) prefix: Rc<str>,
    pub(super) calendar_key: Rc<str>,
    pub(super) today: Option<DateValue>,
    pub(super) show_picker: bool,
    pub(super) read_only: bool,
}

impl DateWiring {
    pub(super) fn bind_picker_toggle(&self, btn: El) -> El {
        let (lens, cal_key, btn_key, today, min, max) = (
            Rc::clone(&self.lens),
            Rc::clone(&self.calendar_key),
            seg_key(&self.prefix, "picker"),
            self.today,
            self.spec.constraints.min,
            self.spec.constraints.max,
        );
        self.bind.press(
            btn,
            Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                let st = lens(s);
                if st.is_picker_open() {
                    st.close_picker();
                    tx.focus(btn_key.clone(), true);
                } else {
                    let anchor = st.popover.open(st.value(), today, min, max);
                    tx.focus(day_key(&cal_key, anchor), true);
                }
            }),
        )
    }

    pub(super) fn bind_container(&self, mut e: El, on_focus_change: Option<FocusFn>) -> El {
        let first_seg = date_segments(self.spec.order)[0];
        let first_key = seg_key(&self.prefix, first_seg.key_suffix());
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
            self.spec.clone(),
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

    pub(super) fn bind_segment(&self, mut e: El, seg: DateSegment) -> El {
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

        let (lens, on_change, on_commit, on_key, spec, prefix, cal_key, today, show_picker, read_only) = (
            Rc::clone(&self.lens),
            self.on_change.clone(),
            self.on_commit.clone(),
            self.on_key.clone(),
            self.spec.clone(),
            Rc::clone(&self.prefix),
            Rc::clone(&self.calendar_key),
            self.today,
            self.show_picker,
            self.read_only,
        );
        e = self.bind.key(
            e,
            Rc::new(move |s: &mut Erased, ev: &KeyEvent, tx: &mut Tx| {
                if let Some(hook) = &on_key && hook(s, ev, tx) {
                    return true;
                }
                let mut ops = DateOps {
                    s,
                    lens: &lens,
                    on_change: &on_change,
                    on_commit: &on_commit,
                    spec: &spec,
                    prefix: &prefix,
                    calendar_key: &cal_key,
                    today,
                    show_picker,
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
                self.spec.clone(),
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
                self.spec.clone(),
            );
            e = self.bind.step_limit(
                e,
                Rc::new(move |s: &mut Erased, to_max: bool, tx: &mut Tx| {
                    let (changed, committed) = lens(s).apply_limit_and_clamp(seg, to_max, &spec);
                    notify(s, tx, changed, committed, &on_change, &on_commit);
                }),
            );

            let (lens, on_change, on_commit, spec) = (
                Rc::clone(&self.lens),
                self.on_change.clone(),
                self.on_commit.clone(),
                self.spec.clone(),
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

        e
    }
}

struct DateOps<'a> {
    s: &'a mut Erased,
    lens: &'a LensFn<DateFieldState>,
    on_change: &'a Option<ValueFn<DateValue>>,
    on_commit: &'a Option<ValueFn<DateValue>>,
    spec: &'a DateSpec,
    prefix: &'a str,
    calendar_key: &'a str,
    today: Option<DateValue>,
    show_picker: bool,
    read_only: bool,
}

impl SegmentOps for DateOps<'_> {
    type Seg = DateSegment;

    fn segments(&self) -> Vec<DateSegment> {
        date_segments(self.spec.order).to_vec()
    }
    fn prefix(&self) -> &str {
        self.prefix
    }
    fn read_only(&self) -> bool {
        self.read_only
    }
    fn phase(&mut self) -> &mut SegmentEditPhase<DateSegment> {
        &mut (self.lens)(self.s).phase
    }
    fn step_segment(&mut self, seg: DateSegment, delta: i32, tx: &mut Tx) {
        let (changed, committed) = (self.lens)(self.s).apply_step_and_clamp(seg, delta, self.spec);
        notify(self.s, tx, changed, committed, self.on_change, self.on_commit);
    }
    fn limit_segment(&mut self, seg: DateSegment, to_max: bool, tx: &mut Tx) {
        let (changed, committed) =
            (self.lens)(self.s).apply_limit_and_clamp(seg, to_max, self.spec);
        notify(self.s, tx, changed, committed, self.on_change, self.on_commit);
    }
    fn clear_segment(&mut self, seg: DateSegment, tx: &mut Tx) {
        let st = (self.lens)(self.s);
        apply_no_effect(&mut st.phase, SegmentEditEvent::Settled(seg));
        st.clear_segment(seg, self.spec.allow_empty);
        let changed = st.sync_after_edit(self.spec);
        notify_change(self.s, tx, changed, self.on_change);
    }
    fn commit(&mut self, tx: &mut Tx) {
        let (changed, committed) = (self.lens)(self.s).commit(self.spec);
        notify(self.s, tx, changed, committed, self.on_change, self.on_commit);
    }
    fn is_separator(&self, _seg: DateSegment, text: &str) -> bool {
        matches!(text, "-" | "/" | ".")
    }
    fn digit_bounds(&mut self, seg: DateSegment) -> Option<(u8, u32, u32, bool)> {
        Some(match seg {
            DateSegment::Year => (4, MIN_YEAR as u32, MAX_YEAR as u32, false),
            DateSegment::Month => (2, 1, 12, false),
            DateSegment::Day => (2, 1, u32::from((self.lens)(self.s).max_day_for_current()), false),
        })
    }
    fn apply_digit(&mut self, seg: DateSegment, value: u32, advance: bool, tx: &mut Tx) {
        (self.lens)(self.s).apply_segment_number(seg, value);
        let changed = (self.lens)(self.s).sync_after_edit(self.spec);
        notify_change(self.s, tx, changed, self.on_change);
        if advance {
            self.focus_neighbor(seg, 1, tx);
        }
    }
    fn alt_down(&mut self, tx: &mut Tx) -> bool {
        if !self.show_picker || self.read_only {
            return false;
        }
        let st = (self.lens)(self.s);
        let anchor = st.popover.open(
            st.value(),
            self.today,
            self.spec.constraints.min,
            self.spec.constraints.max,
        );
        tx.focus(day_key(self.calendar_key, anchor), true);
        true
    }
}

pub(super) struct DateTimeWiring {
    pub(super) bind: Rc<dyn Bind>,
    pub(super) lens: LensFn<DateTimeFieldState>,
    pub(super) on_change: Option<ValueFn<DateTimeValue>>,
    pub(super) on_commit: Option<ValueFn<DateTimeValue>>,
    pub(super) on_key: Option<KeyFn>,
    pub(super) spec: DateTimeSpec,
    pub(super) prefix: Rc<str>,
    pub(super) read_only: bool,
}

impl DateTimeWiring {
    pub(super) fn bind_container(&self, mut e: El, on_focus_change: Option<FocusFn>) -> El {
        let first_seg = DateTimeSegment::Date(date_segments(self.spec.order)[0]);
        let first_key = seg_key(&self.prefix, first_seg.key_suffix());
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

    pub(super) fn bind_segment(&self, mut e: El, seg: DateTimeSegment) -> El {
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
                let mut ops = DateTimeOps {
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

struct DateTimeOps<'a> {
    s: &'a mut Erased,
    lens: &'a LensFn<DateTimeFieldState>,
    on_change: &'a Option<ValueFn<DateTimeValue>>,
    on_commit: &'a Option<ValueFn<DateTimeValue>>,
    spec: &'a DateTimeSpec,
    prefix: &'a str,
    read_only: bool,
}

impl SegmentOps for DateTimeOps<'_> {
    type Seg = DateTimeSegment;

    fn segments(&self) -> Vec<DateTimeSegment> {
        date_time_segments(self.spec.order, self.spec.time.cycle, self.spec.time.show_seconds)
    }
    fn prefix(&self) -> &str {
        self.prefix
    }
    fn read_only(&self) -> bool {
        self.read_only
    }
    fn phase(&mut self) -> &mut SegmentEditPhase<DateTimeSegment> {
        &mut (self.lens)(self.s).phase
    }
    fn step_segment(&mut self, seg: DateTimeSegment, delta: i32, tx: &mut Tx) {
        let (changed, committed) = (self.lens)(self.s).apply_step_and_clamp(seg, delta, self.spec);
        notify(self.s, tx, changed, committed, self.on_change, self.on_commit);
    }
    fn limit_segment(&mut self, seg: DateTimeSegment, to_max: bool, tx: &mut Tx) {
        let (changed, committed) =
            (self.lens)(self.s).apply_limit_and_clamp(seg, to_max, self.spec);
        notify(self.s, tx, changed, committed, self.on_change, self.on_commit);
    }
    fn clear_segment(&mut self, seg: DateTimeSegment, tx: &mut Tx) {
        let st = (self.lens)(self.s);
        apply_no_effect(&mut st.phase, SegmentEditEvent::Settled(seg));
        st.clear_segment(seg, self.spec);
        let changed = st.sync_after_edit(self.spec);
        notify_change(self.s, tx, changed, self.on_change);
    }
    fn commit(&mut self, tx: &mut Tx) {
        let (changed, committed) = (self.lens)(self.s).commit(self.spec);
        notify(self.s, tx, changed, committed, self.on_change, self.on_commit);
    }
    fn is_separator(&self, seg: DateTimeSegment, text: &str) -> bool {
        matches!(
            (seg, text),
            (DateTimeSegment::Date(_), "-" | "/" | " ") | (DateTimeSegment::Time(_), ":")
        )
    }
    fn digit_bounds(&mut self, seg: DateTimeSegment) -> Option<(u8, u32, u32, bool)> {
        Some(match seg {
            DateTimeSegment::Date(DateSegment::Year) => (4, MIN_YEAR as u32, MAX_YEAR as u32, false),
            DateTimeSegment::Date(DateSegment::Month) => (2, 1, 12, false),
            DateTimeSegment::Date(DateSegment::Day) => {
                (2, 1, u32::from((self.lens)(self.s).max_day_for_current()), false)
            }
            DateTimeSegment::Time(TimeSegment::Hour) => match self.spec.time.cycle {
                HourCycle::H24 => (2, 0, 23, false),
                HourCycle::H12 => (2, 1, 12, true),
            },
            DateTimeSegment::Time(TimeSegment::Minute | TimeSegment::Second) => (2, 0, 59, false),
            DateTimeSegment::Time(TimeSegment::Period) => return None,
        })
    }
    fn apply_digit(&mut self, seg: DateTimeSegment, value: u32, advance: bool, tx: &mut Tx) {
        (self.lens)(self.s).apply_segment_number(seg, value, self.spec);
        let changed = (self.lens)(self.s).sync_after_edit(self.spec);
        notify_change(self.s, tx, changed, self.on_change);
        if advance {
            self.focus_neighbor(seg, 1, tx);
        }
    }
    fn period_text(&mut self, seg: DateTimeSegment, text: &str, tx: &mut Tx) -> bool {
        if seg != DateTimeSegment::Time(TimeSegment::Period) {
            return false;
        }
        let next_pm = match text.chars().next() {
            Some('a' | 'A') => Some(false),
            Some('p' | 'P') => Some(true),
            Some(' ') => Some(!(self.lens)(self.s).time.pm_raw().unwrap_or(false)),
            _ => None,
        };
        let Some(pm) = next_pm else {
            return false;
        };
        let st = (self.lens)(self.s);
        apply_no_effect(&mut st.phase, SegmentEditEvent::Settled(seg));
        st.time.set_period(pm);
        if self.spec.is_bounded() && let Some(dt) = st.assembled(self.spec) {
            let clamped = self.spec.clamp(dt);
            st.sync_slots_from(clamped);
        }
        let changed = st.sync_after_edit(self.spec);
        notify_change(self.s, tx, changed, self.on_change);
        true
    }
}
