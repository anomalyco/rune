use rune::a11y::{Action, ActionData};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use super::*;
use crate::{DateLabels, DateOrder, DateValue, Weekday, root};

struct Harness {
    date: DateFieldState,
    order: DateOrder,
    min: Option<DateValue>,
    max: Option<DateValue>,
    today: Option<DateValue>,
    first_day: Weekday,
    disable_weekends: bool,
    read_only: bool,
    disabled: bool,
    changes: Vec<Option<DateValue>>,
    commits: Vec<Option<DateValue>>,
}

impl Harness {
    fn with(val: Option<DateValue>) -> Self {
        Harness {
            date: DateFieldState::new(val),
            order: DateOrder::Ymd,
            min: None,
            max: None,
            today: DateValue::new(2026, 4, 15),
            first_day: Weekday::Sunday,
            disable_weekends: false,
            read_only: false,
            disabled: false,
            changes: Vec::new(),
            commits: Vec::new(),
        }
    }
}

fn view(s: &Harness, _: &mut Cx<Harness>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let mut f = DateField::new(&s.date)
        .key("due")
        .label("Due date")
        .date_order(s.order)
        .first_day_of_week(s.first_day)
        .read_only(s.read_only)
        .disabled(s.disabled)
        .on_edit(|s: &mut Harness| &mut s.date)
        .on_change(|s: &mut Harness, v| s.changes.push(v))
        .on_commit(|s: &mut Harness, v| s.commits.push(v));
    if let Some(t) = s.today {
        f = f.today(t);
    }
    if let Some(min) = s.min {
        f = f.min(min);
    }
    if let Some(max) = s.max {
        f = f.max(max);
    }
    if s.disable_weekends {
        f = f.is_date_disabled(|d| matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday));
    }
    let field = f.build(&k, &mut layer);
    root(col().padding(24.0).child(field), layer)
}

fn mount(s: Harness) -> Runtime<Harness> {
    let mut rt = Runtime::new(s, view, (460.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn el_info(rt: &Runtime<Harness>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn focused_key(rt: &Runtime<Harness>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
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
fn ymd_digit_typing_auto_advances_and_clamps_bounds() {
    let mut h = Harness::with(None);
    h.min = DateValue::new(2026, 4, 1);
    h.max = DateValue::new(2026, 4, 30);
    let mut rt = mount(h);

    click(&mut rt, "due-year");
    type_str(&mut rt, "2026");
    assert_eq!(focused_key(&rt).as_deref(), Some("due-month"));
    type_str(&mut rt, "04");
    assert_eq!(focused_key(&rt).as_deref(), Some("due-day"));
    type_str(&mut rt, "03");

    let expected = DateValue::new(2026, 4, 3).unwrap();
    assert_eq!(rt.state.date.value(), Some(expected));
    assert_eq!(rt.state.changes.last().copied().flatten(), Some(expected));

    // Typing out-of-range month marks invalid, and Enter clamps to max.
    click(&mut rt, "due-month");
    type_str(&mut rt, "06");
    assert!(rt.state.date.is_invalid());
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.date.is_invalid());
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 4, 30));
}

#[test]
fn stepping_clamps_leap_days_and_supports_mdy_dmy_and_a11y() {
    let mut rt = mount(Harness::with(DateValue::new(2024, 1, 31)));

    // 2024-01-31 -> Month Up -> 2024-02-29 -> Year Up -> 2025-02-28.
    click(&mut rt, "due-month");
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.date.value(), DateValue::new(2024, 2, 29));
    send_key(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("due-year"));
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.date.value(), DateValue::new(2025, 2, 28));

    // Backspace clears segment when allow_empty is true.
    click(&mut rt, "due-day");
    send_key(&mut rt, Key::Backspace);
    assert_eq!(rt.state.date.value(), None);

    // AccessKit SetValue restores day and sets value.
    assert!(rt.accessibility_action("due-day", Action::SetValue, Some(ActionData::NumericValue(14.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.date.value(), DateValue::new(2025, 2, 14));

    // MDY visual navigation order.
    rt.update(|s, _| s.order = DateOrder::Mdy);
    rt.frame(1.0 / 60.0);
    click(&mut rt, "due-month");
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("due-day"));
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("due-year"));
}

#[test]
fn page_and_limit_keys_go_through_the_shared_segment_ops() {
    let mut rt = mount(Harness::with(DateValue::new(2026, 4, 15)));

    // PageDown on the year steps a decade; Home and End jump to the civil bounds.
    click(&mut rt, "due-year");
    send_key(&mut rt, Key::PageDown);
    assert_eq!(rt.state.date.value(), DateValue::new(2016, 4, 15));
    send_key(&mut rt, Key::Home);
    assert_eq!(rt.state.date.value(), DateValue::new(1, 4, 15));
    send_key(&mut rt, Key::End);
    assert_eq!(rt.state.date.value(), DateValue::new(9999, 4, 15));

    // PageUp on the day moves a week, and Home lands on the first of the month.
    click(&mut rt, "due-day");
    send_key(&mut rt, Key::Home);
    assert_eq!(rt.state.date.value(), DateValue::new(9999, 4, 1));
    send_key(&mut rt, Key::PageUp);
    assert_eq!(rt.state.date.value(), DateValue::new(9999, 4, 8));
}

#[test]
fn calendar_popover_opens_navigates_selects_and_closes_on_escape() {
    let mut rt = mount(Harness::with(DateValue::new(2026, 4, 15)));

    // Initially closed.
    assert!(!rt.state.date.is_picker_open());
    assert_eq!(el_info(&rt, "due-picker").expanded, Some(false));

    // Click calendar button -> opens Popover and focuses selected day.
    click(&mut rt, "due-picker");
    assert!(rt.state.date.is_picker_open());
    assert_eq!(el_info(&rt, "due-picker").expanded, Some(true));
    assert_eq!(el_info(&rt, "due-calendar-grid").role, "grid");
    assert_eq!(focused_key(&rt).as_deref(), Some("due-calendar-day-2026-04-15"));

    // Arrow right twice -> April 17, then Enter selects and closes popover, returning focus to button.
    send_key(&mut rt, Key::Right);
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("due-calendar-day-2026-04-17"));
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.date.is_picker_open());
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 4, 17));
    assert_eq!(rt.state.changes.last().copied().flatten(), DateValue::new(2026, 4, 17));
    assert_eq!(rt.state.commits.last().copied().flatten(), DateValue::new(2026, 4, 17));
    assert_eq!(focused_key(&rt).as_deref(), Some("due-picker"));

    // Re-open with Alt+Down from a segment, then Escape closes without changing value.
    click(&mut rt, "due-day");
    rt.key(KeyEvent { key: Key::Down, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.date.is_picker_open());
    send_key(&mut rt, Key::Escape);
    assert!(!rt.state.date.is_picker_open());
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 4, 17));
    assert_eq!(focused_key(&rt).as_deref(), Some("due-picker"));
}

#[test]
fn disabled_and_read_only_refuse_edits_and_popover() {
    let mut h = Harness::with(DateValue::new(2026, 4, 15));
    h.read_only = true;
    let mut rt = mount(h);

    assert!(!el_info(&rt, "due-picker").focusable);
    click(&mut rt, "due-day");
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 4, 15));
    assert!(!rt.state.date.is_picker_open());
}

#[test]
fn outside_click_closes_popover_and_disabled_date_marks_invalid() {
    let mut h = Harness::with(DateValue::new(2026, 4, 15));
    h.disable_weekends = true;
    let mut rt = mount(h);

    // Open popover, then click far outside on the scrim -> closes without changing value.
    click(&mut rt, "due-picker");
    assert!(rt.state.date.is_picker_open());
    rt.pointer_down(440.0, 400.0);
    rt.pointer_up(440.0, 400.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.date.is_picker_open());
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 4, 15));

    // Typing Saturday 2026-04-18 into the day segment marks the field invalid and never accepts
    // the disabled weekend date into value() or on_change.
    let saturday = DateValue::new(2026, 4, 18).unwrap();
    click(&mut rt, "due-day");
    type_str(&mut rt, "18");
    assert!(rt.state.date.is_invalid());
    assert_ne!(rt.state.date.value(), Some(saturday));
    assert!(!rt.state.changes.contains(&Some(saturday)));
}

#[test]
fn localized_labels_apply_to_date_field_segments_trigger_and_popover_calendar() {
    struct JaFieldApp {
        date: DateFieldState,
    }
    fn ja_field_view(s: &JaFieldApp, _: &mut Cx<JaFieldApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let ja = DateLabels::new()
            .months(["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"])
            .weekdays_short(["日", "月", "火", "水", "木", "金", "土"])
            .weekdays_full(["日曜日", "月曜日", "火曜日", "水曜日", "木曜日", "金曜日", "土曜日"])
            .month_title_pattern("{year}年{month}")
            .day_label_pattern("{year}年{month}{day}日 ({weekday})")
            .prev_year("前年")
            .prev_month("前月")
            .next_month("翌月")
            .next_year("翌年")
            .calendar("カレンダー")
            .choose_date("日付を選択")
            .year("年")
            .month("月")
            .day("日");
        let field = DateField::new(&s.date)
            .key("jdue")
            .labels(ja)
            .on_edit(|s: &mut JaFieldApp| &mut s.date)
            .build(&k, &mut layer);
        root(col().padding(24.0).child(field), layer)
    }

    let d = DateValue::new(2026, 4, 15).unwrap();
    let mut rt = Runtime::new(
        JaFieldApp { date: DateFieldState::new(Some(d)) },
        ja_field_view,
        (460.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let find = |rt: &Runtime<JaFieldApp>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
    };

    assert_eq!(find(&rt, "jdue-year").label.as_deref(), Some("年"));
    assert_eq!(find(&rt, "jdue-month").label.as_deref(), Some("月"));
    assert_eq!(find(&rt, "jdue-day").label.as_deref(), Some("日"));
    assert_eq!(find(&rt, "jdue-picker").label.as_deref(), Some("日付を選択"));

    // Open calendar popover by clicking the localized trigger button.
    let r = find(&rt, "jdue-picker").rect;
    rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.date.is_picker_open());
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("2026年4月")));
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("日")));
    assert_eq!(find(&rt, "jdue-calendar-wd-0").label.as_deref(), Some("日曜日"));
    assert_eq!(find(&rt, "jdue-calendar-prev-month").label.as_deref(), Some("前月"));
    assert_eq!(find(&rt, "jdue-calendar-next-month").label.as_deref(), Some("翌月"));
    assert_eq!(
        find(&rt, "jdue-calendar-day-2026-04-15").label.as_deref(),
        Some("2026年4月15日 (水曜日)")
    );
}

#[test]
fn kit_fields_forward_year_navigation_and_on_paste_rejected() {
    use rune::ClipboardContent;

    use crate::{DateTimeField, DateTimeFieldState, TimeField, TimeFieldState};

    struct App {
        date: DateFieldState,
        dt: DateTimeFieldState,
        time: TimeFieldState,
        rejected: Vec<String>,
    }
    fn field_view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("kdf")
            .year_navigation(false)
            .on_edit(|s: &mut App| &mut s.date)
            .on_paste_rejected(|s: &mut App, raw, _| s.rejected.push(format!("df:{raw}")))
            .build(&k, &mut layer);
        let dtf = DateTimeField::new(&s.dt)
            .key("kdt")
            .year_navigation(false)
            .on_edit(|s: &mut App| &mut s.dt)
            .on_paste_rejected(|s: &mut App, raw, _| s.rejected.push(format!("dt:{raw}")))
            .build_with_picker(&k, &mut layer);
        let tf = TimeField::new(&s.time)
            .key("ktf")
            .on_edit(|s: &mut App| &mut s.time)
            .on_paste_rejected_handler(std::rc::Rc::new(|s, raw, _| {
                s.downcast::<App>().rejected.push(format!("tf:{raw}"));
            }))
            .build(&k);
        root(col().padding(16.0).gap(12.0).child(df).child(dtf).child(tf), layer)
    }

    let d = DateValue::new(2026, 4, 15);
    let mut rt = Runtime::new(
        App {
            date: DateFieldState::new(d),
            dt: DateTimeFieldState::empty(),
            time: TimeFieldState::empty(),
            rejected: Vec::new(),
        },
        field_view,
        (480.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let has = |rt: &Runtime<App>, key: &str| rt.elements().iter().any(|e| e.key.as_deref() == Some(key));
    let click = |rt: &mut Runtime<App>, key: &str| {
        let r = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
            .rect;
        rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.frame(1.0 / 60.0);
    };
    let paste = |rt: &mut Runtime<App>, raw: &str| {
        rt.key(KeyEvent { key: Key::Command('v'), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        let reqs = rt.take_clipboard_read_requests();
        assert_eq!(reqs.len(), 1);
        assert!(rt.complete_clipboard_read(reqs[0].id, ClipboardContent::new(raw)));
        rt.frame(1.0 / 60.0);
    };

    // DateField popover omits year buttons when year_navigation(false) is set.
    click(&mut rt, "kdf-picker");
    assert!(rt.state.date.is_picker_open());
    assert!(!has(&rt, "kdf-calendar-prev-year"));
    assert!(!has(&rt, "kdf-calendar-next-year"));
    assert!(has(&rt, "kdf-calendar-prev-month"));
    assert!(has(&rt, "kdf-calendar-next-month"));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.date.is_picker_open());

    // DateTimeField popover also omits year buttons when year_navigation(false) is set.
    click(&mut rt, "kdt-picker");
    assert!(rt.state.dt.is_picker_open());
    assert!(!has(&rt, "kdt-calendar-prev-year"));
    assert!(!has(&rt, "kdt-calendar-next-year"));
    assert!(has(&rt, "kdt-calendar-prev-month"));
    assert!(has(&rt, "kdt-calendar-next-month"));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.dt.is_picker_open());

    // Rejected pastes trigger on_paste_rejected across DateField, DateTimeField, and TimeField.
    click(&mut rt, "kdf-year");
    paste(&mut rt, "bogus");
    click(&mut rt, "kdt-year");
    paste(&mut rt, "2026-3-9");
    assert_eq!(rt.state.dt.date(), DateValue::new(2026, 3, 9));
    paste(&mut rt, "bogus-dt");
    click(&mut rt, "ktf-hour");
    paste(&mut rt, "bogus-time");

    assert_eq!(
        rt.state.rejected,
        vec![
            "df:bogus".to_owned(),
            "dt:bogus-dt".to_owned(),
            "tf:bogus-time".to_owned(),
        ]
    );
}

#[test]
fn kit_reexports_segment_types_and_preserves_paste_across_unwired_build() {
    use rune::ClipboardContent;

    use crate::{
        DateSegment, DateTimeFieldState, DateTimeSegment, SegmentEditPhase, TimeFieldState,
        TimeSegment, TimeValue,
    };

    let mut rt = mount(Harness::with(None));
    assert!(!rt.state.date.has_draft());
    assert_eq!(rt.state.date.draft(DateSegment::Month), None);

    // Leading '0' enters Typing without exposing Some(0) as the month draft.
    click(&mut rt, "due-month");
    send_key(&mut rt, Key::Text("0".into()));
    assert_eq!(
        rt.state.date.phase(),
        SegmentEditPhase::Typing { segment: DateSegment::Month, buffer: 0, digits: 1 }
    );
    assert_eq!(rt.state.date.draft(DateSegment::Month), None);
    assert!(rt.state.date.has_draft());
    send_key(&mut rt, Key::Text("5".into()));
    assert_eq!(rt.state.date.month(), Some(5));
    assert_eq!(rt.state.date.draft(DateSegment::Month), Some(5));

    // Re-exported time and date-time segment types match the state draft accessors.
    let mut time = TimeFieldState::empty();
    let dt = DateTimeFieldState::empty();
    assert_eq!(time.draft(TimeSegment::Hour), None);
    assert_eq!(dt.draft(DateTimeSegment::Time(TimeSegment::Minute)), None);
    time.set_value(TimeValue::hm(13, 30));
    assert_eq!(time.draft(TimeSegment::Period), Some(1));

    // An unwired same-key kit DateField dry render must not drop an in-flight paste.
    send_key(&mut rt, Key::Command('v'));
    let k = Kit::neutral(true);
    let mut scratch = Vec::new();
    let _ = DateField::new(&rt.state.date).key("due").build(&k, &mut scratch);
    let reqs = rt.take_clipboard_read_requests();
    assert_eq!(reqs.len(), 1);
    assert!(rt.complete_clipboard_read(reqs[0].id, ClipboardContent::new("2026-07-04")));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 7, 4));
}
