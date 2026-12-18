use rune::machine::Attempt;
use rune::{Key, KeyEvent, Mods};

use crate::date_time::{
    DateFieldState, DateOrder, DateSegment, DateTimeFieldState, DateTimeSegment, DateTimeValue,
    DateValue, HourCycle, SegmentEditPhase, TimeFieldState, TimeSegment, TimeValue,
};

use super::*;

#[test]
fn digits_decimal_dedup_negative_max_len_backspace_clear_and_submit() {
    let cfg = NumericEntryConfig {
        max_len: Some(6),
        allow_decimal: true,
        decimal_separator: ".".to_owned(),
        leading_zero_on_decimal: false,
        allow_negative: true,
    };
    let mut s = String::new();
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Backspace, &cfg), StringEditOutcome::Noop);
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Clear, &cfg), StringEditOutcome::Noop);
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Digit(10), &cfg), StringEditOutcome::Rejected);

    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Digit(1), &cfg), StringEditOutcome::Changed);
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Digit(2), &cfg), StringEditOutcome::Changed);
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Decimal, &cfg), StringEditOutcome::Changed);
    // Duplicate decimal rejected.
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Decimal, &cfg), StringEditOutcome::Rejected);
    assert_eq!(s, "12.");

    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Sign, &cfg), StringEditOutcome::Changed);
    assert_eq!(s, "-12.");
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Digit(5), &cfg), StringEditOutcome::Changed);
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Digit(0), &cfg), StringEditOutcome::Completed);
    assert_eq!(s, "-12.50");
    // Beyond max_len rejected.
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Digit(9), &cfg), StringEditOutcome::Rejected);
    // Toggling sign OFF succeeds even at max_len.
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Sign, &cfg), StringEditOutcome::Changed);
    assert_eq!(s, "12.50");

    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Action, &cfg), StringEditOutcome::Submitted);
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Backspace, &cfg), StringEditOutcome::Changed);
    assert_eq!(s, "12.5");
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Clear, &cfg), StringEditOutcome::Cleared);
    assert!(s.is_empty());
}

#[test]
fn custom_locale_decimal_separator_and_leading_zero() {
    let cfg = NumericEntryConfig {
        max_len: Some(5),
        allow_decimal: true,
        decimal_separator: ",".to_owned(),
        leading_zero_on_decimal: true,
        allow_negative: false,
    };
    let mut s = String::new();
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Sign, &cfg), StringEditOutcome::Rejected);
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Decimal, &cfg), StringEditOutcome::Changed);
    assert_eq!(s, "0,");
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Decimal, &cfg), StringEditOutcome::Rejected);
    assert_eq!(apply_pad_key_to_string(&mut s, PadKey::Backspace, &cfg), StringEditOutcome::Changed);
    assert_eq!(s, "0");

    // Multi-char separator deletes cleanly as one unit.
    let multi = NumericEntryConfig {
        max_len: None,
        allow_decimal: true,
        decimal_separator: "::".to_owned(),
        leading_zero_on_decimal: false,
        allow_negative: false,
    };
    let mut m = "4".to_owned();
    assert_eq!(apply_pad_key_to_string(&mut m, PadKey::Decimal, &multi), StringEditOutcome::Changed);
    assert_eq!(m, "4::");
    assert_eq!(apply_pad_key_to_string(&mut m, PadKey::Backspace, &multi), StringEditOutcome::Changed);
    assert_eq!(m, "4");
}

#[test]
fn key_event_translations_ignore_modifiers() {
    let ev = pad_key_to_key_event(PadKey::Digit(7), ".").unwrap();
    assert_eq!(key_event_to_pad_key(&ev, "."), Some(PadKey::Digit(7)));
    let dec = pad_key_to_key_event(PadKey::Decimal, ",").unwrap();
    assert_eq!(key_event_to_pad_key(&dec, ","), Some(PadKey::Decimal));
    assert_eq!(pad_key_to_key_event(PadKey::Clear, "."), None);
    assert_eq!(pad_key_to_key_event(PadKey::Digit(12), "."), None);

    let modified = KeyEvent {
        key: Key::Text("5".to_owned()),
        mods: Mods { ctrl: true, ..Mods::default() },
    };
    assert_eq!(key_event_to_pad_key(&modified, "."), None);
}

#[test]
fn hold_state_clear_default_and_stale_attempts() {
    let mut st = NumberPadState::new();
    let cfg = NumberPadHoldConfig::default();
    assert_eq!(cfg.mode, BackspaceHold::Clear);
    assert_eq!(st.phase(), NumberPadPhase::Idle);

    // Non-finite clock/delay ignored cleanly.
    let fx = st.step(NumberPadEvent::BackspaceDown { now: f64::NAN, config: cfg });
    assert!(fx.is_empty());
    assert!(!st.is_holding());

    let fx: Vec<_> = st.step(NumberPadEvent::BackspaceDown { now: 1.0, config: cfg }).into_iter().collect();
    assert_eq!(fx.len(), 1);
    let NumberPadEffect::WakeAt { attempt: a1, due } = fx[0] else { panic!("expected WakeAt") };
    assert!((due - (1.0 + DEFAULT_CLEAR_DELAY)).abs() < 1e-9);
    assert!(st.is_holding());

    // Before due or stale attempt: nothing fires.
    assert!(st.poll(1.2).is_empty());
    assert!(st.step(NumberPadEvent::Timeout { attempt: Attempt(a1.0 + 99), now: 10.0 }).is_empty());
    assert!(st.is_holding());

    // Reaching due emits Clear once and enters Cleared.
    assert_eq!(st.poll(due), vec![PadKey::Clear]);
    assert_eq!(st.phase(), NumberPadPhase::Cleared);
    assert!(st.poll(due + 1.0).is_empty());

    // Release arms trailing-tap suppression once.
    st.end_backspace();
    assert_eq!(st.phase(), NumberPadPhase::Idle);
    assert!(st.take_suppress_press());
    assert!(!st.take_suppress_press());

    // Cancel clears without suppressing a future tap.
    let _fx: Vec<_> = st.step(NumberPadEvent::BackspaceDown { now: 5.0, config: cfg }).into_iter().collect();
    st.cancel();
    assert!(!st.take_suppress_press());
    assert!(!st.reset());
}

#[test]
fn hold_state_repeat_mode_and_burst_cap() {
    let mut st = NumberPadState::new();
    let cfg = NumberPadHoldConfig {
        mode: BackspaceHold::Repeat,
        clear_delay: 0.55,
        repeat_delay: 0.40,
        repeat_interval: 0.10,
    };
    let fx: Vec<_> = st.step(NumberPadEvent::BackspaceDown { now: 0.0, config: cfg }).into_iter().collect();
    assert!(matches!(fx.as_slice(), [NumberPadEffect::WakeAt { due, .. }] if (*due - 0.40).abs() < 1e-9));
    assert!(st.poll(0.39).is_empty());

    let (keys, next) = st.poll_with_wake(0.40);
    assert_eq!(keys, vec![PadKey::Backspace]);
    assert!(next.is_some_and(|d| (d - 0.50).abs() < 1e-9));

    let (keys2, _) = st.poll_with_wake(0.71);
    assert_eq!(keys2, vec![PadKey::Backspace; 3]);

    // Huge clock jump is capped so polling cannot spin unboundedly.
    let (burst, _) = st.poll_with_wake(1000.0);
    assert_eq!(burst.len(), 32);

    st.end_backspace();
    assert!(st.take_suppress_press());
}

#[test]
fn hold_state_off_never_schedules_wake() {
    let mut st = NumberPadState::new();
    let cfg = NumberPadHoldConfig { mode: BackspaceHold::Off, ..NumberPadHoldConfig::default() };
    assert!(st.step(NumberPadEvent::BackspaceDown { now: 1.0, config: cfg }).is_empty());
    assert!(!st.is_holding());
    assert_eq!(st.due(), None);
}

#[test]
fn date_pad_buffer_dmy_leap_year_and_disabled_digits() {
    let mut buf = DatePadBuffer::new(DateOrder::Dmy);
    assert_eq!(buf.formatted(), "__/__/____");
    assert_eq!(buf.active_segment(), Some(DateSegment::Day));

    // Day tens: only 0..=3 allowed.
    for d in 0..=3 {
        assert!(!buf.disabled_digit(d), "day tens {d} should be enabled");
    }
    for d in 4..=9 {
        assert!(buf.disabled_digit(d), "day tens {d} should be disabled");
    }
    assert_eq!(buf.apply(PadKey::Digit(4)), PadEntryOutcome::Rejected);

    // After typing '3' into day, only '0' and '1' stay enabled.
    assert_eq!(buf.apply(PadKey::Digit(3)), PadEntryOutcome::Changed(None));
    assert!(!buf.disabled_digit(0) && !buf.disabled_digit(1));
    for d in 2..=9 {
        assert!(buf.disabled_digit(d), "day 3{d} must be disabled");
    }

    // Typing '1' -> day 31; month tens only 0 or 1 (month cannot start with 2!).
    assert_eq!(buf.apply(PadKey::Digit(1)), PadEntryOutcome::Changed(None));
    assert_eq!(buf.active_segment(), Some(DateSegment::Month));
    assert!(!buf.disabled_digit(0) && !buf.disabled_digit(1));
    for d in 2..=9 {
        assert!(buf.disabled_digit(d), "month tens {d} must be disabled");
    }

    // Day 31 + month '0' -> Feb(2), Apr(4), Jun(6), Sep(9) disabled!
    assert_eq!(buf.apply(PadKey::Digit(0)), PadEntryOutcome::Changed(None));
    for bad in [0, 2, 4, 6, 9] {
        assert!(buf.disabled_digit(bad), "31/0{bad} does not exist");
    }
    for ok in [1, 3, 5, 7, 8] {
        assert!(!buf.disabled_digit(ok), "31/0{ok} should be enabled");
    }

    // Backspace steps back cleanly across month -> day.
    assert_eq!(buf.apply(PadKey::Backspace), PadEntryOutcome::Changed(None));
    assert_eq!(buf.apply(PadKey::Backspace), PadEntryOutcome::Changed(None));
    assert_eq!(buf.active_segment(), Some(DateSegment::Day));
    assert_eq!(buf.apply(PadKey::Clear), PadEntryOutcome::Cleared);

    // Feb 29 leap-year validation in DMY order (year comes LAST!).
    for d in [2, 9, 0, 2, 2, 0, 2] {
        assert_eq!(buf.push_digit(d), PadEntryOutcome::Changed(None));
    }
    // 2020, 2024, 2028 are leap years; others disabled.
    for d in 0..=9 {
        assert_eq!(buf.disabled_digit(d), !matches!(d, 0 | 4 | 8), "29/02/202{d}");
    }
    assert_eq!(
        buf.push_digit(4),
        PadEntryOutcome::Completed(DateValue::new(2024, 2, 29).unwrap())
    );
    assert_eq!(buf.formatted(), "29/02/2024");

    // Century non-leap year 1900 vs 1904/1908.
    let mut century = DatePadBuffer::new(DateOrder::Dmy);
    for d in [2, 9, 0, 2, 1, 9, 0] {
        assert_eq!(century.push_digit(d), PadEntryOutcome::Changed(None));
    }
    assert!(century.disabled_digit(0), "1900 is not a leap year");
    assert!(!century.disabled_digit(4), "1904 is a leap year");
    assert!(!century.disabled_digit(8), "1908 is a leap year");
}

#[test]
fn date_pad_buffer_ymd_mdy_and_bounds() {
    let min = DateValue::new(2024, 3, 15);
    let max = DateValue::new(2026, 11, 20);
    let mut ymd = DatePadBuffer::new(DateOrder::Ymd).min(min).max(max);
    // Only leading year digit '2' can reach 2024..=2026.
    for d in 0..=9 {
        assert_eq!(ymd.disabled_digit(d), d != 2);
    }
    for d in [2, 0, 2, 4] {
        assert_eq!(ymd.push_digit(d), PadEntryOutcome::Changed(None));
    }
    assert_eq!(ymd.push_digit(0), PadEntryOutcome::Changed(None));
    // In 2024, min is March so 01 and 02 are disabled.
    assert!(ymd.disabled_digit(1) && ymd.disabled_digit(2));
    assert!(!ymd.disabled_digit(3));
    assert_eq!(ymd.push_digit(3), PadEntryOutcome::Changed(None));
    assert!(ymd.disabled_digit(0), "days 01..09 below 2024-03-15");
    assert!(!ymd.disabled_digit(1));
    assert_eq!(ymd.push_digit(1), PadEntryOutcome::Changed(None));
    assert!(ymd.disabled_digit(4));
    assert_eq!(
        ymd.push_digit(5),
        PadEntryOutcome::Completed(DateValue::new(2024, 3, 15).unwrap())
    );
    assert_eq!(ymd.formatted(), "2024-03-15");

    // Pre-filled MDY round-trip.
    let mdy = DatePadBuffer::from_value(DateOrder::Mdy, DateValue::new(1992, 4, 9));
    assert_eq!(mdy.formatted(), "04/09/1992");
    assert_eq!(mdy.value(), DateValue::new(1992, 4, 9));

    // Inverted bounds reject every digit.
    let inv = DatePadBuffer::new(DateOrder::Ymd).min(max).max(min);
    assert_eq!(inv.disabled_digits(), [true; 10]);
}

#[test]
fn time_pad_buffer_h24_h12_seconds_bounds_and_rollover() {
    let mut t24 = TimePadBuffer::new(HourCycle::H24).show_seconds(true);
    assert_eq!(t24.formatted(), "__:__:__");
    assert_eq!(t24.active_segment(), Some(TimeSegment::Hour));
    assert!(!t24.disabled_digit(2) && t24.disabled_digit(3));
    assert_eq!(t24.push_digit(2), PadEntryOutcome::Changed(None));
    for d in 0..=9 {
        assert_eq!(t24.disabled_digit(d), d > 3, "2{d}:xx");
    }
    for d in [3, 5, 9, 5] {
        assert_eq!(t24.push_digit(d), PadEntryOutcome::Changed(None));
    }
    assert_eq!(t24.push_digit(9), PadEntryOutcome::Completed(TimeValue::new(23, 59, 59).unwrap()));

    // Rollover across midnight when unbounded.
    assert_eq!(t24.step_minutes(2), TimeValue::new(0, 1, 59));
    assert_eq!(t24.step_minutes(-5), TimeValue::new(23, 56, 59));

    // Clamping when bounded.
    t24.set_bounds(TimeValue::hm(9, 0), TimeValue::hm(17, 0));
    t24.set_value(TimeValue::hm(16, 45));
    assert_eq!(t24.step_minutes(60), TimeValue::hm(17, 0));
    assert_eq!(t24.step_minutes(-600), TimeValue::hm(9, 0));

    // 12-hour cycle AM/PM conversion (12:30 AM = 00:30, 12:30 PM = 12:30).
    let mut t12 = TimePadBuffer::new(HourCycle::H12).pm(false);
    assert!(!t12.disabled_digit(0) && !t12.disabled_digit(1) && t12.disabled_digit(2));
    for d in [1, 2, 3] {
        assert_eq!(t12.push_digit(d), PadEntryOutcome::Changed(None));
    }
    assert_eq!(t12.push_digit(0), PadEntryOutcome::Completed(TimeValue::hm(0, 30).unwrap()));
    assert_eq!(t12.formatted(), "12:30 AM");
    assert!(t12.toggle_pm());
    assert_eq!(t12.value(), TimeValue::hm(12, 30));
    assert_eq!(t12.formatted(), "12:30 PM");

    // Sub-minute bounds with show_seconds(false) reject impossible minute.
    let sub = TimePadBuffer::new(HourCycle::H24)
        .min(TimeValue::new(9, 30, 15))
        .max(TimeValue::new(9, 30, 45));
    assert_eq!(sub.disabled_digits(), [true; 10]);
}

#[test]
fn date_time_pad_buffer_flows_across_boundary_and_steps_back() {
    let min = DateTimeValue::new(DateValue::new(2026, 6, 10).unwrap(), TimeValue::hm(14, 0).unwrap());
    let max = DateTimeValue::new(DateValue::new(2026, 6, 12).unwrap(), TimeValue::hm(10, 30).unwrap());
    let mut dt = DateTimePadBuffer::new(DateOrder::Ymd, HourCycle::H24).min(Some(min)).max(Some(max));

    for d in [2, 0, 2, 6, 0, 6, 1, 0] {
        assert_eq!(dt.apply(PadKey::Digit(d)), PadEntryOutcome::Changed(None));
    }
    assert_eq!(dt.active_segment(), Some(DateTimeSegment::Time(TimeSegment::Hour)));
    // On lower boundary day (2026-06-10), min time is 14:00 so hour tens '0' is disabled.
    assert!(dt.disabled_digit(0));
    assert!(!dt.disabled_digit(1) && !dt.disabled_digit(2));

    assert_eq!(dt.apply(PadKey::Digit(1)), PadEntryOutcome::Changed(None));
    assert!(dt.disabled_digit(3) && !dt.disabled_digit(4));
    assert_eq!(dt.apply(PadKey::Digit(4)), PadEntryOutcome::Changed(None));
    assert_eq!(dt.apply(PadKey::Digit(0)), PadEntryOutcome::Changed(None));
    assert_eq!(dt.apply(PadKey::Digit(5)), PadEntryOutcome::Completed(
        DateTimeValue::new(DateValue::new(2026, 6, 10).unwrap(), TimeValue::hm(14, 5).unwrap())
    ));

    // Backspace steps smoothly from time back into date.
    for _ in 0..5 {
        assert_eq!(dt.apply(PadKey::Backspace), PadEntryOutcome::Changed(None));
    }
    assert_eq!(dt.active_segment(), Some(DateTimeSegment::Date(DateSegment::Day)));
    assert_eq!(dt.date().len(), 7);
}

#[test]
fn hold_state_rejects_invalid_repeat_interval_and_suppresses_on_overflow() {
    for bad in [0.0, -0.0, -0.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut st = NumberPadState::new();
        let cfg = NumberPadHoldConfig { mode: BackspaceHold::Repeat, repeat_interval: bad, ..Default::default() };
        assert!(st.step(NumberPadEvent::BackspaceDown { now: 0.0, config: cfg }).is_empty());
        assert_eq!((st.phase(), st.is_holding(), st.due()), (NumberPadPhase::Idle, false, None));
    }
    // Single-step overflow and 32-burst resync overflow never store f64::INFINITY or drop suppression.
    for (now, delay, interval, expected) in
        [(f64::MAX - 1e307, 0.5e307, 1e308, 1usize), (0.0, 1e306, 1e306, 32)]
    {
        let mut st = NumberPadState::new();
        let cfg = NumberPadHoldConfig { mode: BackspaceHold::Repeat, repeat_delay: delay, repeat_interval: interval, ..Default::default() };
        assert_eq!(st.step(NumberPadEvent::BackspaceDown { now, config: cfg }).into_iter().count(), 1);
        assert!(st.due().is_some_and(|(_, d)| d.is_finite()));
        let (keys, wake) = st.poll_with_wake(f64::MAX);
        assert_eq!((keys.len(), wake, st.due(), st.phase()), (expected, None, None, NumberPadPhase::Cleared));
        assert!(st.is_holding() && st.poll(f64::MAX).is_empty());
        st.end_backspace();
        assert!(st.take_suppress_press());
    }
}

fn allow_digits(digits: &[usize]) -> [bool; 10] {
    std::array::from_fn(|i| !digits.contains(&i))
}

#[test]
fn date_disabled_digits_uses_partial_draft_slots_and_unknown_year_cap() {
    let mut st = DateFieldState::empty();
    let min = DateValue::new(2024, 5, 10);
    let max = DateValue::new(2024, 8, 20);

    // Idle returns all enabled even when bounds are set or inverted.
    assert_eq!(date_disabled_digits(&st, min, max), [false; 10]);
    assert_eq!(date_disabled_digits(&st, max, min), [false; 10]);

    // Inverted bounds disable all digits when a segment is focused.
    st.phase = SegmentEditPhase::Focused {
        segment: DateSegment::Year,
    };
    assert_eq!(date_disabled_digits(&st, max, min), [true; 10]);

    // Year-only partial draft (`value() == None`) still restricts month bounds.
    st.apply_segment_number(DateSegment::Year, 2024);
    st.phase = SegmentEditPhase::Focused {
        segment: DateSegment::Month,
    };
    assert_eq!(st.value(), None);
    let m = date_disabled_digits(&st, min, max);
    assert!(!m[0] && m[1] && m[4] && !m[5] && !m[8] && m[9]);

    // Leap year 2024 + February allows day 29 while `value()` stays `None`.
    st.apply_segment_number(DateSegment::Month, 2);
    st.phase = SegmentEditPhase::Typing {
        segment: DateSegment::Day,
        buffer: 2,
        digits: 1,
    };
    assert_eq!(st.value(), None);
    assert!(!date_disabled_digits(&st, None, None)[9]);

    // Non-leap year 2023 + February disables day 29.
    st.apply_segment_number(DateSegment::Year, 2023);
    let m = date_disabled_digits(&st, None, None);
    assert!(!m[8] && m[9]);

    // Unknown year + February follows `DEFAULT_STEP_YEAR` (2026 -> 28 days).
    let mut no_year = DateFieldState::empty();
    no_year.apply_segment_number(DateSegment::Month, 2);
    no_year.phase = SegmentEditPhase::Typing {
        segment: DateSegment::Day,
        buffer: 2,
        digits: 1,
    };
    assert_eq!(
        (no_year.year(), no_year.month(), no_year.value()),
        (None, Some(2), None)
    );
    let m = date_disabled_digits(&no_year, None, None);
    assert!(!m[8] && m[9]);
}

#[test]
fn time_disabled_digits_uses_partial_drafts_and_h12_bounds() {
    let mut t = TimeFieldState::empty();
    let lo = TimeValue::new(9, 30, 40);
    let hi = TimeValue::new(17, 10, 20);

    // Hour-only partial draft restricts minutes; hour+minute restricts seconds.
    t.apply_segment_number(TimeSegment::Hour, 9, HourCycle::H24);
    t.phase = SegmentEditPhase::Focused {
        segment: TimeSegment::Minute,
    };
    assert_eq!(t.value(), None);
    let m = time_disabled_digits(&t, HourCycle::H24, lo, hi);
    assert!(m[2] && !m[3] && !m[5] && m[6]);

    t.apply_segment_number(TimeSegment::Minute, 30, HourCycle::H24);
    t.phase = SegmentEditPhase::Focused {
        segment: TimeSegment::Second,
    };
    assert_eq!(t.value(), None);
    let m = time_disabled_digits(&t, HourCycle::H24, lo, hi);
    assert!(m[3] && !m[4] && !m[5] && m[6]);

    // Period segment disables all digits.
    t.phase = SegmentEditPhase::Focused {
        segment: TimeSegment::Period,
    };
    assert_eq!(time_disabled_digits(&t, HourCycle::H12, lo, hi), [true; 10]);

    // H12 range `14:00..=16:00` only permits `0` (for `02..=04`) and `2, 3, 4` when period unset.
    let mut h12 = TimeFieldState::empty();
    h12.phase = SegmentEditPhase::Focused {
        segment: TimeSegment::Hour,
    };
    let pm_lo = TimeValue::hm(14, 0);
    let pm_hi = TimeValue::hm(16, 0);
    assert_eq!(h12.is_pm(), None);
    assert_eq!(
        time_disabled_digits(&h12, HourCycle::H12, pm_lo, pm_hi),
        allow_digits(&[0, 2, 3, 4]),
    );
    h12.set_period(false);
    assert_eq!(
        time_disabled_digits(&h12, HourCycle::H12, pm_lo, pm_hi),
        [true; 10]
    );
    h12.set_period(true);
    assert_eq!(
        time_disabled_digits(&h12, HourCycle::H12, pm_lo, pm_hi),
        allow_digits(&[0, 2, 3, 4]),
    );

    // Mid-entry `1` on empty `12:00..=12:59` defaults period to AM; `2` stays enabled.
    let mut noon = TimeFieldState::empty();
    noon.apply_segment_number(TimeSegment::Hour, 1, HourCycle::H12);
    noon.phase = SegmentEditPhase::Typing {
        segment: TimeSegment::Hour,
        buffer: 1,
        digits: 1,
    };
    assert_eq!(noon.is_pm(), Some(false));
    assert_eq!(
        time_disabled_digits(
            &noon,
            HourCycle::H12,
            TimeValue::hm(12, 0),
            TimeValue::hm(12, 59)
        ),
        allow_digits(&[2]),
    );

    // Midnight-only `00:15..=00:45` enables `1`, then `2` after typing `1`.
    let mut mid = TimeFieldState::empty();
    mid.phase = SegmentEditPhase::Focused {
        segment: TimeSegment::Hour,
    };
    let mid_lo = TimeValue::hm(0, 15);
    let mid_hi = TimeValue::hm(0, 45);
    assert_eq!(
        time_disabled_digits(&mid, HourCycle::H12, mid_lo, mid_hi),
        allow_digits(&[1])
    );
    mid.phase = SegmentEditPhase::Typing {
        segment: TimeSegment::Hour,
        buffer: 1,
        digits: 1,
    };
    assert_eq!(
        time_disabled_digits(&mid, HourCycle::H12, mid_lo, mid_hi),
        allow_digits(&[2])
    );
    // Empty `11:00..=12:59` H12 field: typing `1` implicitly defaults `is_pm()` to `Some(false)`,
    // yet period was NOT explicitly chosen, so both `1` (`11 AM`) and `2` (`12 PM`) stay enabled.
    let noon_span_lo = TimeValue::hm(11, 0);
    let noon_span_hi = TimeValue::hm(12, 59);
    let mut span = TimeFieldState::empty();
    span.phase = SegmentEditPhase::Focused { segment: TimeSegment::Hour };
    assert_eq!(time_disabled_digits(&span, HourCycle::H12, noon_span_lo, noon_span_hi), allow_digits(&[1]));
    span.apply_segment_number(TimeSegment::Hour, 1, HourCycle::H12);
    span.phase = SegmentEditPhase::Typing { segment: TimeSegment::Hour, buffer: 1, digits: 1 };
    assert_eq!(span.is_pm(), Some(false));
    assert_eq!(time_disabled_digits(&span, HourCycle::H12, noon_span_lo, noon_span_hi), allow_digits(&[1, 2]));
    span.set_period(false);
    assert_eq!(time_disabled_digits(&span, HourCycle::H12, noon_span_lo, noon_span_hi), allow_digits(&[1]));
    span.set_period(true);
    assert_eq!(time_disabled_digits(&span, HourCycle::H12, noon_span_lo, noon_span_hi), allow_digits(&[2]));
    span.clear_segment(TimeSegment::Period, true, HourCycle::H12);
    assert_eq!(time_disabled_digits(&span, HourCycle::H12, noon_span_lo, noon_span_hi), allow_digits(&[1, 2]));
    span.apply_segment_number(TimeSegment::Hour, 12, HourCycle::H12);
    span.phase = SegmentEditPhase::Typing { segment: TimeSegment::Hour, buffer: 12, digits: 2 };
    assert_eq!(time_disabled_digits(&span, HourCycle::H12, noon_span_lo, noon_span_hi), [true; 10]);
}

#[test]
fn date_time_disabled_digits_partial_time_and_inverted_bounds() {
    let day = DateValue::new(2026, 6, 10).unwrap();
    let lo = Some(DateTimeValue::new(day, TimeValue::hm(15, 0).unwrap()));
    let hi = Some(DateTimeValue::new(day, TimeValue::hm(14, 0).unwrap()));

    let mut dt = DateTimeFieldState::empty();
    assert_eq!(
        date_time_disabled_digits(&dt, HourCycle::H24, lo, hi),
        [false; 10]
    );

    // Same-day inverted DateTimeValue bounds disable digits on both date and time segments.
    dt.phase = SegmentEditPhase::Focused {
        segment: DateTimeSegment::Date(DateSegment::Day),
    };
    assert_eq!(
        date_time_disabled_digits(&dt, HourCycle::H24, lo, hi),
        [true; 10]
    );
    dt.phase = SegmentEditPhase::Focused {
        segment: DateTimeSegment::Time(TimeSegment::Hour),
    };
    assert_eq!(
        date_time_disabled_digits(&dt, HourCycle::H24, lo, hi),
        [true; 10]
    );

    // Partial time draft on boundary day narrows minutes even while `time()` is `None`.
    let b_lo = Some(DateTimeValue::new(day, TimeValue::hm(9, 30).unwrap()));
    let b_hi = Some(DateTimeValue::new(day, TimeValue::hm(17, 0).unwrap()));
    dt.set_date(Some(day));
    dt.time
        .apply_segment_number(TimeSegment::Hour, 9, HourCycle::H24);
    dt.phase = SegmentEditPhase::Focused {
        segment: DateTimeSegment::Time(TimeSegment::Minute),
    };
    assert_eq!(dt.time(), None);
    let m = date_time_disabled_digits(&dt, HourCycle::H24, b_lo, b_hi);
    assert!(m[2] && !m[3]);
}

#[test]
fn hold_state_guards_non_finite_delays_and_timeout_now() {
    for bad in [0.0, -0.0, -0.25, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut clear_st = NumberPadState::new();
        let clear_cfg = NumberPadHoldConfig {
            mode: BackspaceHold::Clear,
            clear_delay: bad,
            ..Default::default()
        };
        assert!(
            clear_st
                .step(NumberPadEvent::BackspaceDown {
                    now: 1.0,
                    config: clear_cfg
                })
                .is_empty()
        );
        assert_eq!(
            (clear_st.phase(), clear_st.due()),
            (NumberPadPhase::Idle, None)
        );

        let mut rep_st = NumberPadState::new();
        let rep_cfg = NumberPadHoldConfig {
            mode: BackspaceHold::Repeat,
            repeat_delay: bad,
            ..Default::default()
        };
        assert!(
            rep_st
                .step(NumberPadEvent::BackspaceDown {
                    now: 1.0,
                    config: rep_cfg
                })
                .is_empty()
        );
        assert_eq!((rep_st.phase(), rep_st.due()), (NumberPadPhase::Idle, None));
    }

    // Overflowing `now + delay` on BackspaceDown stays idle with no deadline.
    let mut ov = NumberPadState::new();
    let ov_cfg = NumberPadHoldConfig {
        mode: BackspaceHold::Clear,
        clear_delay: 1e308,
        ..Default::default()
    };
    assert!(
        ov.step(NumberPadEvent::BackspaceDown {
            now: f64::MAX,
            config: ov_cfg
        })
        .is_empty()
    );
    assert_eq!((ov.phase(), ov.due()), (NumberPadPhase::Idle, None));

    // Timeout with non-finite `now` advances to the stored finite `due` without leaking NaN/Inf.
    let mut st = NumberPadState::new();
    let cfg = NumberPadHoldConfig::default();
    let fx: Vec<_> = st
        .step(NumberPadEvent::BackspaceDown {
            now: 2.0,
            config: cfg,
        })
        .into_iter()
        .collect();
    let NumberPadEffect::WakeAt { attempt, .. } = fx[0] else {
        panic!("expected WakeAt")
    };
    let out: Vec<_> = st
        .step(NumberPadEvent::Timeout {
            attempt,
            now: f64::NAN,
        })
        .into_iter()
        .collect();
    assert_eq!(out, vec![NumberPadEffect::Emit(PadKey::Clear)]);
    assert_eq!((st.phase(), st.due()), (NumberPadPhase::Cleared, None));
    // Finite sub-ULP delays/intervals that round back to `now` (`1.0 + 1e-20 == 1.0`) must not
    // schedule a deadline or emit a 32-backspace burst on the same timestamp.
    let sub_ulp = 1e-20;
    let mut sub_clear = NumberPadState::new();
    let sub_clear_cfg = NumberPadHoldConfig { mode: BackspaceHold::Clear, clear_delay: sub_ulp, ..Default::default() };
    assert!(sub_clear.step(NumberPadEvent::BackspaceDown { now: 1.0, config: sub_clear_cfg }).is_empty());
    assert_eq!((sub_clear.phase(), sub_clear.due()), (NumberPadPhase::Idle, None));

    let mut sub_rep_delay = NumberPadState::new();
    let sub_rep_delay_cfg = NumberPadHoldConfig {
        mode: BackspaceHold::Repeat,
        repeat_delay: sub_ulp,
        repeat_interval: sub_ulp,
        ..Default::default()
    };
    assert!(sub_rep_delay.step(NumberPadEvent::BackspaceDown { now: 1.0, config: sub_rep_delay_cfg }).is_empty());
    assert_eq!((sub_rep_delay.phase(), sub_rep_delay.due()), (NumberPadPhase::Idle, None));

    let mut sub_rep = NumberPadState::new();
    let sub_rep_cfg = NumberPadHoldConfig {
        mode: BackspaceHold::Repeat,
        repeat_delay: 0.5,
        repeat_interval: sub_ulp,
        ..Default::default()
    };
    let down_fx: Vec<_> = sub_rep.step(NumberPadEvent::BackspaceDown { now: 0.5, config: sub_rep_cfg }).into_iter().collect();
    assert_eq!(down_fx.len(), 1);
    let tick_fx: Vec<_> = sub_rep.step(NumberPadEvent::Tick { now: 1.0 }).into_iter().collect();
    assert_eq!(tick_fx, vec![NumberPadEffect::Emit(PadKey::Backspace)]);
    assert_eq!((sub_rep.phase(), sub_rep.due()), (NumberPadPhase::Cleared, None));
    assert!(sub_rep.step(NumberPadEvent::Tick { now: 1.0 }).is_empty());
}
