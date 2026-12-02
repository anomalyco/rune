//! Event wiring and keyboard handling for [`DateField`](super::DateField).

use std::rc::Rc;

use rune::{Direction, El, Key, KeyEvent, Tx};

use super::calendar::day_key;
use super::field_state::{DateFieldState, DateSpec};
use crate::controls::time_field::bind::{Bind, Erased, FocusFn, KeyFn, LensFn, ValueFn};
use crate::controls::time_field::machine::{
    DateSegment, EditEffect, EditEvent, date_segments, neighbor, step,
};
use crate::controls::time_field::segment_ui::seg_key;
use crate::controls::time_field::value::{MAX_YEAR, MIN_YEAR};
use crate::DateValue;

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

fn notify(
    s: &mut Erased,
    tx: &mut Tx,
    changed: Option<Option<DateValue>>,
    committed: Option<DateValue>,
    on_change: &Option<ValueFn<DateValue>>,
    on_commit: &Option<ValueFn<DateValue>>,
) {
    if let Some(v) = changed && let Some(cb) = on_change {
        cb(s, v, tx);
    }
    if let Some(cb) = on_commit {
        cb(s, committed, tx);
    }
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

    pub(super) fn bind_segment(&self, mut e: El, seg: DateSegment) -> El {
        let lens = Rc::clone(&self.lens);
        e = self.bind.focus_change(
            e,
            Rc::new(move |s: &mut Erased, focused: bool, _tx: &mut Tx| {
                let ev = if focused { EditEvent::SegmentFocused(seg) } else { EditEvent::SegmentBlurred(seg) };
                let _ = step(&mut lens(s).phase, ev);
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
                handle_date_key(
                    s,
                    ev,
                    tx,
                    seg,
                    &lens,
                    &on_change,
                    &on_commit,
                    &spec,
                    &prefix,
                    &cal_key,
                    today,
                    show_picker,
                    read_only,
                )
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
                    if let Some((changed, committed)) = lens(s).apply_a11y_set(seg, target, &spec) {
                        notify(s, tx, changed, committed, &on_change, &on_commit);
                    }
                }),
            );
        }

        e
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_date_key(
    s: &mut Erased,
    ev: &KeyEvent,
    tx: &mut Tx,
    seg: DateSegment,
    lens: &LensFn<DateFieldState>,
    on_change: &Option<ValueFn<DateValue>>,
    on_commit: &Option<ValueFn<DateValue>>,
    spec: &DateSpec,
    prefix: &str,
    calendar_key: &str,
    today: Option<DateValue>,
    show_picker: bool,
    read_only: bool,
) -> bool {
    if ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.logo && ev.key == Key::Down {
        if show_picker && !read_only {
            let st = lens(s);
            let anchor = st.popover.open(st.value(), today, spec.constraints.min, spec.constraints.max);
            tx.focus(day_key(calendar_key, anchor), true);
            return true;
        }
        return false;
    }
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return false;
    }
    let segs = date_segments(spec.order);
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
            st.clear_segment(seg, spec.allow_empty);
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
            if matches!(txt.as_str(), "-" | "/" | ".") {
                if let Some(next) = neighbor(&segs, seg, 1) {
                    tx.focus(seg_key(prefix, next.key_suffix()), true);
                }
                return true;
            }
            if read_only {
                return false;
            }
            let Some(digit) = txt
                .chars()
                .next()
                .filter(|c| txt.len() == 1 && c.is_ascii_digit())
                .and_then(|c| c.to_digit(10))
            else {
                return false;
            };
            let (max_digits, min, max) = match seg {
                DateSegment::Year => (4u8, MIN_YEAR as u32, MAX_YEAR as u32),
                DateSegment::Month => (2u8, 1u32, 12u32),
                DateSegment::Day => (2u8, 1u32, u32::from(lens(s).max_day_for_current())),
            };
            let effects = step(
                &mut lens(s).phase,
                EditEvent::Digit { segment: seg, digit, max_digits, min, max, zero_to_max: false },
            );
            for eff in effects {
                if let EditEffect::ApplyDigit { segment, value, advance } = eff {
                    lens(s).apply_segment_number(segment, value);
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
