use rune::accesskit::{Action, ActionData};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use super::*;
use super::super::{DateValue, TimeValue};

struct Harness {
    dt: DateTimeFieldState,
    order: DateOrder,
    cycle: HourCycle,
    show_seconds: bool,
    min: Option<DateTimeValue>,
    max: Option<DateTimeValue>,
    picker_open: bool,
    picker_toggles: usize,
    changes: Vec<Option<DateTimeValue>>,
    commits: Vec<Option<DateTimeValue>>,
}

impl Harness {
    fn with(val: Option<DateTimeValue>) -> Self {
        Harness {
            dt: DateTimeFieldState::new(val),
            order: DateOrder::Ymd,
            cycle: HourCycle::H24,
            show_seconds: false,
            min: None,
            max: None,
            picker_open: false,
            picker_toggles: 0,
            changes: Vec::new(),
            commits: Vec::new(),
        }
    }
}

fn view(s: &Harness, _: &mut Cx<Harness>) -> El {
    let k = Kit::neutral(true);
    let mut f = DateTimeField::new(&s.dt)
        .key("dt")
        .label("Schedule")
        .date_order(s.order)
        .hour_cycle(s.cycle)
        .show_seconds(s.show_seconds)
        .date_picker_open(s.picker_open)
        .date_picker_controls("cal-popover")
        .on_date_picker_toggle(|s: &mut Harness, _| {
            s.picker_open = !s.picker_open;
            s.picker_toggles += 1;
        })
        .on_edit(|s: &mut Harness| &mut s.dt)
        .on_change(|s: &mut Harness, v| s.changes.push(v))
        .on_commit(|s: &mut Harness, v| s.commits.push(v));
    if let Some(min) = s.min {
        f = f.min(min);
    }
    if let Some(max) = s.max {
        f = f.max(max);
    }
    col().padding(16.0).child(f.build(&k))
}

fn mount(s: Harness) -> Runtime<Harness> {
    let mut rt = Runtime::new(s, view, (420.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn focused_key(rt: &Runtime<Harness>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn el_info(rt: &Runtime<Harness>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn click(rt: &mut Runtime<Harness>, key: &str) {
    let r = el_info(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn send_key(rt: &mut Runtime<Harness>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn type_str(rt: &mut Runtime<Harness>, s: &str) {
    for ch in s.chars() {
        send_key(rt, Key::Text(ch.to_string()));
    }
}

#[test]
fn combined_digit_entry_crosses_date_into_time_segments() {
    let mut rt = mount(Harness::with(None));
    click(&mut rt, "dt-year");

    // Type full date + time continuously: 2026 -> 04 -> 15 -> 14 -> 30.
    type_str(&mut rt, "2026");
    assert_eq!(focused_key(&rt).as_deref(), Some("dt-month"));
    type_str(&mut rt, "04");
    assert_eq!(focused_key(&rt).as_deref(), Some("dt-day"));
    type_str(&mut rt, "15");
    assert_eq!(focused_key(&rt).as_deref(), Some("dt-hour"));
    type_str(&mut rt, "14");
    assert_eq!(focused_key(&rt).as_deref(), Some("dt-minute"));
    type_str(&mut rt, "30");

    let expected = DateTimeValue::new(
        DateValue::new(2026, 4, 15).unwrap(),
        TimeValue::hm(14, 30).unwrap(),
    );
    assert_eq!(rt.state.dt.value(), Some(expected));
    assert_eq!(rt.state.changes.last().copied().flatten(), Some(expected));
}

#[test]
fn stepping_month_and_year_clamps_leap_days() {
    let initial = DateTimeValue::new(
        DateValue::new(2024, 1, 31).unwrap(),
        TimeValue::hm(10, 0).unwrap(),
    );
    let mut rt = mount(Harness::with(Some(initial)));

    // 2024-01-31 -> step Month up -> 2024-02-29 (leap year).
    click(&mut rt, "dt-month");
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.dt.date(), DateValue::new(2024, 2, 29));

    // 2024-02-29 -> step Year up -> 2025-02-28 (non-leap year).
    send_key(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("dt-year"));
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.dt.date(), DateValue::new(2025, 2, 28));
    assert_eq!(rt.state.dt.time(), TimeValue::hm(10, 0));
}

#[test]
fn combined_min_max_clamps_across_date_and_time() {
    let min = DateTimeValue::new(DateValue::new(2026, 5, 10).unwrap(), TimeValue::hm(9, 0).unwrap());
    let max = DateTimeValue::new(DateValue::new(2026, 5, 10).unwrap(), TimeValue::hm(17, 0).unwrap());
    let mut h = Harness::with(Some(DateTimeValue::new(DateValue::new(2026, 5, 10).unwrap(), TimeValue::hm(10, 0).unwrap())));
    h.min = Some(min);
    h.max = Some(max);
    let mut rt = mount(h);

    // Stepping day down clamps back to min date+time.
    click(&mut rt, "dt-day");
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.dt.value(), Some(min));

    // Stepping hour past 17:00 clamps to max.
    click(&mut rt, "dt-hour");
    send_key(&mut rt, Key::End);
    assert_eq!(rt.state.dt.value(), Some(max));
}

#[test]
fn date_picker_popover_hook_and_set_date_preserve_time() {
    let initial = DateTimeValue::new(DateValue::new(2026, 4, 15).unwrap(), TimeValue::hm(16, 45).unwrap());
    let mut h = Harness::with(Some(initial));
    h.cycle = HourCycle::H12;
    h.show_seconds = true;
    let mut rt = mount(h);

    let picker = el_info(&rt, "dt-picker");
    assert_eq!(picker.role, "button");
    assert_eq!(picker.label.as_deref(), Some("Choose date"));
    assert_eq!(picker.expanded, Some(false));

    // Pressing calendar button toggles popover state.
    click(&mut rt, "dt-picker");
    assert_eq!(rt.state.picker_toggles, 1);
    assert!(rt.state.picker_open);
    assert_eq!(el_info(&rt, "dt-picker").expanded, Some(true));

    // Simulating a calendar popover pick updates date while preserving time (16:45).
    let picked = DateValue::new(2026, 6, 1).unwrap();
    rt.update(|s, _| s.dt.set_date(Some(picked)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dt.value(), Some(DateTimeValue::new(picked, TimeValue::hm(16, 45).unwrap())));

    // Verify all segment a11y labels and roles.
    assert_eq!(el_info(&rt, "dt").role, "group");
    assert_eq!(el_info(&rt, "dt").label.as_deref(), Some("Schedule"));
    for (key, name) in [
        ("dt-year", "Year"),
        ("dt-month", "Month"),
        ("dt-day", "Day"),
        ("dt-hour", "Hour"),
        ("dt-minute", "Minute"),
        ("dt-second", "Second"),
        ("dt-period", "AM/PM"),
    ] {
        let info = el_info(&rt, key);
        assert_eq!(info.role, "spinbutton", "{key}");
        assert_eq!(info.label.as_deref(), Some(name), "{key}");
    }

    // AccessKit SetValue on Day and Increment on Hour.
    assert!(rt.accessibility_action("dt-day", Action::SetValue, Some(ActionData::NumericValue(20.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dt.date(), DateValue::new(2026, 6, 20));

    assert!(rt.accessibility_action("dt-hour", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dt.time(), TimeValue::hm(17, 45));
}

#[test]
fn date_order_mdy_and_dmy_navigate_in_visual_order() {
    let initial = DateTimeValue::new(DateValue::new(2026, 4, 15).unwrap(), TimeValue::hm(9, 0).unwrap());
    let mut h = Harness::with(Some(initial));
    h.order = DateOrder::Mdy;
    let mut rt = mount(h);

    click(&mut rt, "dt-month");
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("dt-day"));
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("dt-year"));
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("dt-hour"));

    rt.update(|s, _| s.order = DateOrder::Dmy);
    rt.frame(1.0 / 60.0);
    click(&mut rt, "dt-day");
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("dt-month"));
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("dt-year"));
}

#[test]
fn build_with_picker_opens_calendar_popover_picks_date_and_preserves_time() {
    use crate::{Weekday, root};

    struct PickerApp {
        dt: DateTimeFieldState,
        min: Option<DateTimeValue>,
        max: Option<DateTimeValue>,
        changes: Vec<Option<DateTimeValue>>,
        commits: Vec<Option<DateTimeValue>>,
    }

    fn picker_view(s: &PickerApp, _: &mut Cx<PickerApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut f = DateTimeField::new(&s.dt)
            .key("sched")
            .label("Meeting")
            .today(DateValue::new(2026, 4, 15).unwrap())
            .first_day_of_week(Weekday::Monday)
            .on_edit(|s: &mut PickerApp| &mut s.dt)
            .on_change(|s: &mut PickerApp, v| s.changes.push(v))
            .on_commit(|s: &mut PickerApp, v| s.commits.push(v));
        if let Some(min) = s.min {
            f = f.min(min);
        }
        if let Some(max) = s.max {
            f = f.max(max);
        }
        let el = f.build_with_picker(&k, &mut layer);
        root(col().padding(24.0).child(el), layer)
    }

    let initial = DateTimeValue::new(DateValue::new(2026, 4, 15).unwrap(), TimeValue::hm(14, 30).unwrap());
    let min = DateTimeValue::new(DateValue::new(2026, 4, 10).unwrap(), TimeValue::hm(9, 0).unwrap());
    let max = DateTimeValue::new(DateValue::new(2026, 4, 20).unwrap(), TimeValue::hm(12, 0).unwrap());
    let mut rt = Runtime::new(
        PickerApp { dt: DateTimeFieldState::new(Some(initial)), min: Some(min), max: Some(max), changes: Vec::new(), commits: Vec::new() },
        picker_view,
        (480.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let find = |rt: &Runtime<PickerApp>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"))
    };
    let click_key = |rt: &mut Runtime<PickerApp>, key: &str| {
        let r = find(rt, key).rect;
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    };

    assert!(!rt.state.dt.is_picker_open());
    click_key(&mut rt, "sched-picker");
    assert!(rt.state.dt.is_picker_open());
    assert_eq!(find(&rt, "sched-calendar-grid").role, "grid");

    // Out-of-bounds date (April 25) is ignored.
    click_key(&mut rt, "sched-calendar-day-2026-04-25");
    assert!(rt.state.dt.is_picker_open());
    assert_eq!(rt.state.dt.value(), Some(initial));

    // Clicking April 18 updates the date while preserving 14:30 and closes the popover.
    click_key(&mut rt, "sched-calendar-day-2026-04-18");
    let expected = DateTimeValue::new(DateValue::new(2026, 4, 18).unwrap(), TimeValue::hm(14, 30).unwrap());
    assert!(!rt.state.dt.is_picker_open());
    assert_eq!(rt.state.dt.value(), Some(expected));
    assert_eq!(rt.state.changes.last().copied().flatten(), Some(expected));
    assert_eq!(rt.state.commits.last().copied().flatten(), Some(expected));

    // Clicking max date (April 20) clamps combined time 14:30 down to max 12:00.
    click_key(&mut rt, "sched-picker");
    click_key(&mut rt, "sched-calendar-day-2026-04-20");
    assert!(!rt.state.dt.is_picker_open());
    assert_eq!(rt.state.dt.value(), Some(max));

    // Opening and pressing Escape closes without mutating the value.
    click_key(&mut rt, "sched-picker");
    assert!(rt.state.dt.is_picker_open());
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.dt.is_picker_open());
    assert_eq!(rt.state.dt.value(), Some(max));
}
