use std::sync::atomic::{AtomicUsize, Ordering};

use rune::machine::Attempt;
use rune::{
    Cx, El, Env, Haptic, HapticOutcome, ImpactStrength, Key, KeyEvent, Mods, Runtime, TouchPhase,
    col,
};
use rune_headless::{DateOrder, DateSegment, DateTimeSegment, TimeSegment};
use rune::rune_json::Value;

use super::*;
use crate::{DateField, DateTimeField, Kit, TimeField, glyphs, root};

fn el_info<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = el_info(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn tap_touch<S: 'static>(rt: &mut Runtime<S>, id: u64, key: &str, t: f64) {
    let r = el_info(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.touch(id, TouchPhase::Started, x, y, t);
    rt.frame(1.0 / 60.0);
    rt.touch(id, TouchPhase::Ended, x, y, t + 0.05);
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn a11y_has_text(v: &Value, needle: &str) -> bool {
    if v["name"].as_str() == Some(needle) {
        return true;
    }
    v["children"].as_array().is_some_and(|cs| cs.iter().any(|c| a11y_has_text(c, needle)))
}

fn a11y_states(v: &Value) -> Vec<&str> {
    v["states"].as_array().map_or(Vec::new(), |s| s.iter().filter_map(Value::as_str).collect())
}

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
fn runtime_string_bound_pin_pad_touch_pointer_complete_haptics_and_submit() {
    #[derive(Default)]
    struct App {
        pin: String,
        changes: Vec<String>,
        completed: Vec<String>,
        submits: usize,
        keys: Vec<PadKey>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().w(300.0).child(
            NumberPad::bind(&s.pin, |a: &mut App| &mut a.pin)
                .key("pin")
                .max_len(4)
                .action(Some(&glyphs::CHECK), "Done")
                .on_change(|a: &mut App, v, _| a.changes.push(v.to_owned()))
                .on_complete(|a: &mut App, v, _| a.completed.push(v.to_owned()))
                .on_submit(|a: &mut App, _| a.submits += 1)
                .on_key(|a: &mut App, key, _| a.keys.push(key))
                .build(&k),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);

    click(&mut rt, "pin-1");
    click(&mut rt, "pin-2");
    tap_touch(&mut rt, 1, "pin-3", 0.2);
    assert_eq!(rt.state.pin, "123");
    assert!(rt.state.completed.is_empty());

    let haptics = rt.take_haptics();
    assert!(haptics.contains(&Haptic::Impact(ImpactStrength::Light)));

    click(&mut rt, "pin-4");
    assert_eq!(rt.state.pin, "1234");
    assert_eq!(rt.state.completed, vec!["1234"]);
    assert!(rt.take_haptics().contains(&Haptic::Notify(HapticOutcome::Success)));

    // 5th digit rejected (pin stays 1234, no extra completion).
    click(&mut rt, "pin-5");
    assert_eq!(rt.state.pin, "1234");
    assert_eq!(rt.state.completed.len(), 1);

    // Backspace deletes last digit.
    click(&mut rt, "pin-backspace");
    assert_eq!(rt.state.pin, "123");

    // Submit action callback fires.
    click(&mut rt, "pin-action");
    assert_eq!(rt.state.submits, 1);
    assert_eq!(rt.state.keys.last().copied(), Some(PadKey::Action));
}

#[test]
fn runtime_disabled_keys_and_whole_pad_ignore_input() {
    #[derive(Default)]
    struct App {
        hits: Vec<PadKey>,
        all_disabled: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut mask = [false; 10];
        mask[7] = true;
        col().w(300.0).child(
            NumberPad::new()
                .key("pad")
                .disabled(s.all_disabled)
                .disabled_digits(mask)
                .disabled_keys(|key| key == PadKey::Digit(3) || key == PadKey::Backspace)
                .haptics(false)
                .on_key(|a: &mut App, key, _| a.hits.push(key))
                .build(&k),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);

    click(&mut rt, "pad-3");
    click(&mut rt, "pad-7");
    click(&mut rt, "pad-backspace");
    assert!(rt.state.hits.is_empty());

    click(&mut rt, "pad-2");
    assert_eq!(rt.state.hits, vec![PadKey::Digit(2)]);
    assert!(rt.take_haptics().is_empty(), "haptics(false) suppresses all haptics");

    rt.update(|s, _| s.all_disabled = true);
    rt.frame(1.0 / 60.0);
    click(&mut rt, "pad-2");
    assert_eq!(rt.state.hits, vec![PadKey::Digit(2)]);
}

#[test]
fn runtime_action_placements_and_equal_column_widths() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().w_full().h_full().items_start().child(
            col()
                .w(316.0)
                .gap(16.0)
                .child(
                    NumberPad::new()
                        .key("auto")
                        .gap(8.0)
                        .decimal(true)
                        .action(None, "Submit amount")
                        .build(&k),
                )
                .child(
                    NumberPad::new()
                        .key("br")
                        .gap(8.0)
                        .action(None, "OK")
                        .action_placement(PadActionPlacement::BottomRight)
                        .build(&k),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (340.0, 760.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Three equal columns: (316 - 16) / 3 = 100 pt each.
    let r1 = el_info(&rt, "auto-1").rect;
    let r2 = el_info(&rt, "auto-2").rect;
    let r3 = el_info(&rt, "auto-3").rect;
    assert!((r1[2] - 100.0).abs() < 0.5);
    assert!((r2[2] - 100.0).abs() < 0.5);
    assert!((r3[2] - 100.0).abs() < 0.5);

    // Auto with decimal moves action to a full-width row below row 4.
    let r0 = el_info(&rt, "auto-0").rect;
    let ra = el_info(&rt, "auto-action").rect;
    assert!(ra[1] > r0[1] + r0[3] - 0.5);
    assert!((ra[2] - 316.0).abs() < 0.5);

    // BottomRight swaps Backspace to bottom-left and puts Action at bottom-right.
    let br_bs = el_info(&rt, "br-backspace").rect;
    let br_0 = el_info(&rt, "br-0").rect;
    let br_act = el_info(&rt, "br-action").rect;
    assert!(br_bs[0] < br_0[0] && br_0[0] < br_act[0]);
}

#[test]
fn runtime_backspace_hold_clear_suppresses_trailing_tap() {
    #[derive(Default)]
    struct App {
        value: String,
        pad: NumberPadState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().w(300.0).child(
            NumberPad::bind(&s.value, |a: &mut App| &mut a.value)
                .key("hold")
                .hold_state(&s.pad, |a: &mut App| &mut a.pad)
                .backspace_hold(BackspaceHold::Clear)
                .build(&k),
        )
    }

    let mut rt = Runtime::new(
        App { value: "9876".to_owned(), pad: NumberPadState::new() },
        view,
        (320.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Quick tap deletes one digit.
    click(&mut rt, "hold-backspace");
    assert_eq!(rt.state.value, "987");

    // Hold past DEFAULT_CLEAR_DELAY -> poll emits Clear -> pointer_up does NOT delete again.
    let r = el_info(&rt, "hold-backspace").rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.pad.is_holding());
    let due = rt.state.pad.due().unwrap().1;
    let emitted = rt.state.pad.poll(due + 0.01);
    assert_eq!(emitted, vec![PadKey::Clear]);
    rt.state.value = "42".to_owned();
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, "42", "trailing tap after Clear hold must be suppressed");
}

#[test]
fn runtime_focus_routed_preserves_date_field_focus_and_disabled_digits() {
    struct App {
        date: DateFieldState,
        time: TimeFieldState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("birth")
            .label("Birth date")
            .date_order(DateOrder::Ymd)
            .on_edit(|a: &mut App| &mut a.date)
            .build(&k, &mut layer);
        let tf = TimeField::new(&s.time)
            .key("alarm")
            .label("Alarm")
            .hour_cycle(HourCycle::H12)
            .on_edit(|a: &mut App| &mut a.time)
            .build(&k);
        let pad = NumberPad::for_date_field(
            &s.date,
            DateValue::new(1900, 1, 1),
            DateValue::new(2026, 12, 31),
        )
        .key("kp")
        .build(&k);
        root(col().w(340.0).gap(12.0).child(df).child(tf).child(pad), layer)
    }

    let mut rt = Runtime::new(
        App { date: DateFieldState::empty(), time: TimeFieldState::empty() },
        view,
        (380.0, 520.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    click(&mut rt, "birth-year");
    assert_eq!(focused_key(&rt).as_deref(), Some("birth-year"));

    // Clicking empty grid gutter or a disabled key on a focus-routed keypad keeps field focus.
    let k1 = el_info(&rt, "kp-1").rect;
    let k2 = el_info(&rt, "kp-2").rect;
    let gutter_x = (k1[0] + k1[2] + k2[0]) * 0.5;
    let gutter_y = k1[1] + k1[3] * 0.5;
    rt.pointer_down(gutter_x, gutter_y);
    rt.pointer_up(gutter_x, gutter_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("birth-year"), "gutter click must keep focus");
    click(&mut rt, "kp-0");
    assert_eq!(focused_key(&rt).as_deref(), Some("birth-year"), "disabled key click must keep focus");

    // Year constrained to 1900..=2026 -> only '1' and '2' enabled!
    let mask = date_disabled_digits(
        &rt.state.date,
        DateValue::new(1900, 1, 1),
        DateValue::new(2026, 12, 31),
    );
    assert!(!mask[1] && !mask[2] && mask[0] && mask[3]);

    for k in ["kp-1", "kp-9", "kp-9", "kp-2"] {
        click(&mut rt, k);
    }
    assert_eq!(focused_key(&rt).as_deref(), Some("birth-month"));

    click(&mut rt, "kp-1");
    // Mid-typing month "1_": only 0, 1, 2 enabled.
    let m_mask = date_disabled_digits(&rt.state.date, None, None);
    assert!(!m_mask[0] && !m_mask[1] && !m_mask[2] && m_mask[3] && m_mask[9]);
    click(&mut rt, "kp-1");
    assert_eq!(focused_key(&rt).as_deref(), Some("birth-day"));

    click(&mut rt, "kp-3");
    // Mid-typing day "3_" in November (30 days): only 0 enabled, 1 disabled.
    let d_mask = date_disabled_digits(&rt.state.date, None, None);
    assert!(!d_mask[0] && d_mask[1] && d_mask[2] && d_mask[9]);
    click(&mut rt, "kp-0");
    assert_eq!(rt.state.date.value(), DateValue::new(1992, 11, 30));

    // Focusing TimeField AM/PM period disables all digits.
    click(&mut rt, "alarm-period");
    assert_eq!(time_disabled_digits(&rt.state.time, HourCycle::H12, None, None), [true; 10]);
}

#[test]
fn runtime_accesskit_labels_roles_and_hidden_inner_text() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().w(300.0).child(
            NumberPad::new()
                .key("ak")
                .label("Passcode keypad")
                .letters(true)
                .decimal(true)
                .decimal_separator(",")
                .negative(true)
                .clear_key(true)
                .action(None, "Confirm")
                .disabled_keys(|key| key == PadKey::Digit(9))
                .build(&k),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 560.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();

    let group = find_a11y(&tree, "ak").expect("keypad group");
    assert_eq!(group["role"], "group");
    assert_eq!(group["name"], "Passcode keypad");

    for d in 0..=9 {
        let node = find_a11y(&tree, &format!("ak-{d}")).expect("digit button");
        assert_eq!(node["role"], "button");
        assert_eq!(node["name"], d.to_string());
    }
    assert!(a11y_states(find_a11y(&tree, "ak-9").unwrap()).contains(&"disabled"));
    assert_eq!(find_a11y(&tree, "ak-backspace").unwrap()["name"], "Delete");
    assert_eq!(find_a11y(&tree, "ak-clear").unwrap()["name"], "Clear");
    assert_eq!(find_a11y(&tree, "ak-decimal").unwrap()["name"], "Decimal separator");
    assert_eq!(find_a11y(&tree, "ak-sign").unwrap()["name"], "Negative sign");
    assert_eq!(find_a11y(&tree, "ak-action").unwrap()["name"], "Confirm");
    assert!(!a11y_has_text(&tree, "ABC"), "letter subtitles must stay hidden from a11y tree");
}

#[test]
fn runtime_hover_and_press_stateless_zero_view_commits() {
    static RUNS: AtomicUsize = AtomicUsize::new(0);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        RUNS.fetch_add(1, Ordering::Relaxed);
        let k = Kit::neutral(true);
        col().w(300.0).child(NumberPad::new().key("zp").haptics(false).build(&k))
    }

    RUNS.store(0, Ordering::Relaxed);
    let mut rt = Runtime::new((), view, (320.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt.check_live_only(false);
    let before = RUNS.load(Ordering::Relaxed);

    let r = el_info(&rt, "zp-5").rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);

    assert_eq!(RUNS.load(Ordering::Relaxed), before, "hover/press feedback must not commit views");
    rt.check_live_only(true);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn runtime_forced_pressed_state_and_increased_contrast_backing() {
    struct App {
        kit: Kit,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().w(300.0).child(
            NumberPad::new()
                .key("hc")
                .appearance(PadAppearance::Minimal)
                .key_state(PadKey::Digit(5), State::Pressed)
                .build(&s.kit),
        )
    }

    let base = Kit::neutral(true);
    let hc = base.increased_contrast();
    let mut rt_base = Runtime::new(App { kit: base }, view, (320.0, 420.0), Env::new(true, 1.0));
    let mut rt_hc = Runtime::new(App { kit: hc }, view, (320.0, 420.0), Env::new(true, 1.0));
    rt_base.frame(0.0);
    rt_hc.frame(0.0);

    let pressed = el_info(&rt_base, "hc-5");
    assert!((pressed.scale - 0.97).abs() < 1e-3, "forced State::Pressed scales to 0.97");
    let rest_base = el_info(&rt_base, "hc-1");
    assert_eq!(rest_base.fill.a, 0.0, "Minimal rest fill is transparent by default");
    assert!(rest_base.border_color.is_none());

    let rest_hc = el_info(&rt_hc, "hc-1");
    assert!(rest_hc.fill.a > 0.99, "Increase Contrast uses solid opaque backing");
    assert!(rest_hc.border_color.is_some(), "Increase Contrast draws a 1 pt border");

    let mut forced = Kit::neutral(true);
    forced.forced = Some(forced.c.text_accent);
    let mut rt_forced =
        Runtime::new(App { kit: forced }, view, (320.0, 420.0), Env::new(true, 1.0));
    rt_forced.frame(0.0);
    assert!(el_info(&rt_forced, "hc-1").border_color.is_some());
}

#[test]
fn runtime_keyboard_entry_and_arrow_navigation_when_focusable() {
    #[derive(Default)]
    struct App {
        hits: Vec<PadKey>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().w(300.0).child(
            NumberPad::new()
                .key("kb")
                .focusable_keys(true)
                .decimal(true)
                .on_key(|a: &mut App, key, _| a.hits.push(key))
                .build(&k),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Focus key 1 via Tab, then test arrow-key grid navigation and direct typing.
    assert!(el_info(&rt, "kb-1").focusable);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("kb-1"));
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("kb-2"));
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("kb-5"));
    rt.key(KeyEvent { key: Key::Text("8".to_owned()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Text(".".to_owned()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hits, vec![PadKey::Digit(8), PadKey::Decimal, PadKey::Backspace]);
}

fn type_text<S: 'static>(rt: &mut Runtime<S>, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
}
fn enter<S: 'static>(rt: &mut Runtime<S>, key: &str, text: &str) { click(rt, key); type_text(rt, text); }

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

#[test]
fn disabled_focus_routed_pad_omits_background_press_handler() {
    let k = Kit::neutral(true);
    assert!(NumberPad::focus_routed().key("en").build(&k).handlers.on_press.is_some());
    assert!(NumberPad::focus_routed().key("dis").disabled(true).build(&k).handlers.on_press.is_none());
    assert!(NumberPad::focus_routed().key("dis-s").state(State::Disabled).build(&k).handlers.on_press.is_none());
}

#[test]
fn runtime_segment_disabled_digits_use_partial_drafts_when_value_is_none() {
    #[derive(Default)]
    struct App { ymd: DateFieldState, nl: DateFieldState, mdy: DateFieldState, t24: TimeFieldState, dt: DateTimeFieldState }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let (k, mut layer) = (Kit::neutral(true), Vec::new());
        let body = col().w(420.0).gap(8.0)
            .child(DateField::new(&s.ymd).key("ymd").date_order(DateOrder::Ymd).on_edit(|a: &mut App| &mut a.ymd).build(&k, &mut layer))
            .child(DateField::new(&s.nl).key("nl").date_order(DateOrder::Ymd).on_edit(|a: &mut App| &mut a.nl).build(&k, &mut layer))
            .child(DateField::new(&s.mdy).key("mdy").date_order(DateOrder::Mdy).on_edit(|a: &mut App| &mut a.mdy).build(&k, &mut layer))
            .child(TimeField::new(&s.t24).key("t24").hour_cycle(HourCycle::H24).show_seconds(true).width(Some(240.0)).on_edit(|a: &mut App| &mut a.t24).build(&k))
            .child(DateTimeField::new(&s.dt).key("dt").date_order(DateOrder::Ymd).hour_cycle(HourCycle::H24).width(Some(360.0)).on_edit(|a: &mut App| &mut a.dt).build(&k))
            .child(NumberPad::for_date_field(&s.mdy, None, None).key("dp").build(&k));
        root(body, layer)
    }
    let mut rt = Runtime::new(App::default(), view, (460.0, 820.0), Env::new(true, 1.0));
    rt.frame(0.0);

    enter(&mut rt, "ymd-year", "2024"); click(&mut rt, "ymd-month");
    let m = date_disabled_digits(&rt.state.ymd, DateValue::new(2024, 5, 10), DateValue::new(2024, 8, 20));
    assert!(rt.state.ymd.value().is_none() && !m[0] && m[1] && m[4] && !m[5] && !m[8] && m[9]);
    enter(&mut rt, "ymd-month", "02"); click(&mut rt, "ymd-day");
    let m = date_disabled_digits(&rt.state.ymd, DateValue::new(2024, 2, 15), None);
    assert!(rt.state.ymd.value().is_none() && m[0] && !m[1] && !m[2] && m[3]);
    enter(&mut rt, "ymd-day", "2");
    assert!(!date_disabled_digits(&rt.state.ymd, None, None)[9]);

    for (k, v) in [("nl-year", "2023"), ("nl-month", "02")] { enter(&mut rt, k, v); }
    assert_eq!(rt.state.nl.value(), None);
    enter(&mut rt, "nl-day", "2");
    let m = date_disabled_digits(&rt.state.nl, None, None);
    assert!(!m[8] && m[9]);

    // Unknown year matches `DateSlots::max_day` (`2026` -> Feb 28): keypad blocks `9`, field clamps `29` to `28`.
    enter(&mut rt, "mdy-month", "02");
    assert_eq!((rt.state.mdy.year(), rt.state.mdy.month(), rt.state.mdy.value()), (None, Some(2), None));
    click(&mut rt, "mdy-day"); click(&mut rt, "dp-2");
    let m = date_disabled_digits(&rt.state.mdy, None, None);
    assert!(!m[8] && m[9]);
    click(&mut rt, "dp-9"); assert_eq!(rt.state.mdy.day(), Some(2));
    type_text(&mut rt, "9"); assert_eq!(rt.state.mdy.day(), Some(28));

    let (t_lo, t_hi) = (TimeValue::new(9, 30, 40), TimeValue::new(17, 10, 20));
    for (k, v, next, lo_ok) in [("t24-hour", "09", "t24-minute", 3usize), ("t24-minute", "30", "t24-second", 4)] {
        enter(&mut rt, k, v); click(&mut rt, next);
        let m = time_disabled_digits(&rt.state.t24, HourCycle::H24, t_lo, t_hi);
        assert!(rt.state.t24.value().is_none() && m[lo_ok - 1] && !m[lo_ok] && !m[5] && m[6]);
    }
    let dt_lo = Some(DateTimeValue::new(DateValue::new(2024, 6, 10).unwrap(), TimeValue::hm(9, 30).unwrap()));
    let dt_hi = Some(DateTimeValue::new(DateValue::new(2024, 8, 20).unwrap(), TimeValue::hm(17, 0).unwrap()));
    enter(&mut rt, "dt-year", "2024"); click(&mut rt, "dt-month");
    let m = date_time_disabled_digits(&rt.state.dt, HourCycle::H24, dt_lo, dt_hi);
    assert!(rt.state.dt.date().is_none() && m[5] && !m[6] && !m[8] && m[9]);
    for (k, v) in [("dt-month", "06"), ("dt-day", "10"), ("dt-hour", "09")] { enter(&mut rt, k, v); }
    click(&mut rt, "dt-minute");
    let m = date_time_disabled_digits(&rt.state.dt, HourCycle::H24, dt_lo, dt_hi);
    assert!(rt.state.dt.time().is_none() && m[2] && !m[3]);
}

#[test]
fn runtime_h12_hour_disabled_digits_respect_bounds_and_period() {
    #[derive(Default)]
    struct App { t12: TimeFieldState, noon: TimeFieldState }
    let allow = |d: &[usize]| -> [bool; 10] { std::array::from_fn(|i| !d.contains(&i)) };
    let (lo, hi, n_lo, n_hi) = (TimeValue::hm(9, 30), TimeValue::hm(17, 0), TimeValue::hm(12, 0), TimeValue::hm(12, 59));
    let mask = |s: &TimeFieldState, a, b| time_disabled_digits(s, HourCycle::H12, a, b);
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let (k, lo, hi) = (Kit::neutral(true), TimeValue::hm(12, 0), TimeValue::hm(12, 59));
        col().w(340.0).gap(8.0)
            .child(TimeField::new(&s.t12).key("t12").hour_cycle(HourCycle::H12).on_edit(|a: &mut App| &mut a.t12).build(&k))
            .child(TimeField::new(&s.noon).key("noon").hour_cycle(HourCycle::H12).min(lo.unwrap()).max(hi.unwrap()).on_edit(|a: &mut App| &mut a.noon).build(&k))
            .child(NumberPad::for_time_field(&s.noon, HourCycle::H12, lo, hi).key("tp").build(&k))
    }
    let mut rt = Runtime::new(App::default(), view, (380.0, 560.0), Env::new(true, 1.0));
    rt.frame(0.0);
    click(&mut rt, "t12-hour");
    assert_eq!((rt.state.t12.is_pm(), mask(&rt.state.t12, lo, hi)), (None, allow(&[0, 1, 2, 3, 4, 5, 9])));
    enter(&mut rt, "t12-hour", "0");
    assert_eq!(mask(&rt.state.t12, lo, hi), allow(&[1, 2, 3, 4, 5, 9]));
    enter(&mut rt, "t12-period", "p"); click(&mut rt, "t12-hour");
    assert_eq!(mask(&rt.state.t12, lo, hi), allow(&[0, 1, 2, 3, 4, 5]));
    assert_eq!(mask(&rt.state.t12, hi, hi), allow(&[0, 5]));
    assert_eq!(mask(&rt.state.t12, TimeValue::hm(13, 0), TimeValue::hm(14, 0)), allow(&[0, 1, 2]));
    enter(&mut rt, "t12-hour", "1");
    assert_eq!((mask(&rt.state.t12, lo, hi), mask(&rt.state.t12, n_lo, n_hi)), (allow(&[2]), allow(&[2])));
    assert_eq!(mask(&rt.state.t12, TimeValue::hm(13, 0), TimeValue::hm(14, 0)), [true; 10]);
    enter(&mut rt, "t12-period", "a"); click(&mut rt, "t12-hour");
    assert_eq!(mask(&rt.state.t12, lo, hi), allow(&[0, 1, 9]));
    assert_eq!(mask(&rt.state.t12, TimeValue::hm(13, 0), hi), [true; 10]);
    assert_eq!(mask(&rt.state.t12, TimeValue::hm(0, 15), TimeValue::hm(0, 45)), allow(&[1]));
    enter(&mut rt, "t12-hour", "1");
    assert_eq!(mask(&rt.state.t12, lo, hi), allow(&[0, 1]));
    assert_eq!(mask(&rt.state.t12, TimeValue::hm(0, 15), TimeValue::hm(0, 45)), allow(&[2]));
    // Empty PM-only 12:00..=12:59: typing `1` defaults period to AM, so `2` must stay enabled.
    click(&mut rt, "noon-hour");
    assert_eq!((rt.state.noon.is_pm(), mask(&rt.state.noon, n_lo, n_hi)), (None, allow(&[1])));
    click(&mut rt, "tp-1");
    assert_eq!((rt.state.noon.is_pm(), mask(&rt.state.noon, n_lo, n_hi)), (Some(false), allow(&[2])));
    click(&mut rt, "tp-2");
    assert_eq!((rt.state.noon.hour(), rt.state.noon.is_pm()), (Some(0), Some(false)));
    for k in ["tp-3", "tp-0"] { click(&mut rt, k); }
    enter(&mut rt, "noon-period", "p");
    assert_eq!((rt.state.noon.hour(), rt.state.noon.is_pm(), rt.state.noon.value()), (Some(12), Some(true), TimeValue::hm(12, 30)));
}