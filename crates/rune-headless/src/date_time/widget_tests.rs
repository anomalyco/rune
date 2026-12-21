//! Runtime integration and WAI-ARIA contract tests for standalone headless [`TimeField`],
//! [`DateField`], [`DateTimeField`], and [`DatePicker`].

use rune::a11y::{Action, ActionData};
use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

use super::*;
use crate::root;

fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if node["key"] == key {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).rect;
    rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
}

fn type_digits<S: 'static>(rt: &mut Runtime<S>, s: &str) {
    for ch in s.chars() {
        send_key(rt, Key::Text(ch.to_string()));
    }
}

#[test]
fn headless_time_field_aria_digit_typing_rtl_and_accesskit() {
    struct App {
        time: TimeFieldState,
        cycle: HourCycle,
        show_seconds: bool,
        disabled: bool,
        read_only: bool,
        rtl: bool,
        changes: Vec<Option<TimeValue>>,
        commits: Vec<Option<TimeValue>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut container = col().padding(8.0).child(
            TimeField::new(&s.time)
                .key("htf")
                .label("Alarm")
                .description("Local wall-clock time")
                .hour_cycle(s.cycle)
                .show_seconds(s.show_seconds)
                .disabled(s.disabled)
                .read_only(s.read_only)
                .render_segment(|seg| {
                    row().size(28.0, 20.0).child(text(seg.display.to_owned()).a11y_hidden())
                })
                .on_edit(|s: &mut App| &mut s.time)
                .on_change(|s: &mut App, v| s.changes.push(v))
                .on_commit(|s: &mut App, v| s.commits.push(v))
                .build(),
        );
        if s.rtl {
            container = container.dir(Direction::Rtl);
        }
        container
    }

    let mut rt = Runtime::new(
        App {
            time: TimeFieldState::new(TimeValue::new(9, 15, 0)),
            cycle: HourCycle::H24,
            show_seconds: true,
            disabled: false,
            read_only: false,
            rtl: false,
            changes: Vec::new(),
            commits: Vec::new(),
        },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // WAI-ARIA group + spinbutton roles, labels, and value strings.
    let group = find_el(&rt, "htf");
    assert_eq!(group.role, "group");
    assert_eq!(group.label.as_deref(), Some("Alarm"));
    let hour_el = find_el(&rt, "htf-hour");
    assert_eq!(hour_el.role, "spinbutton");
    assert_eq!(hour_el.label.as_deref(), Some("Hour"));
    let tree = rt.accessibility_json();
    let hour = find_a11y(&tree, "htf-hour").expect("hour spinbutton");
    assert_eq!(hour["role"], "spin-button");
    assert_eq!(hour["value"], "09");

    // Digit typing auto-advances across hour -> minute -> second.
    click_key(&mut rt, "htf-hour");
    assert_eq!(focused_key(&rt).as_deref(), Some("htf-hour"));
    type_digits(&mut rt, "143045");
    assert_eq!(rt.state.time.value(), TimeValue::new(14, 30, 45));
    assert_eq!(focused_key(&rt).as_deref(), Some("htf-second"));

    // RTL flips Left/Right movement.
    rt.update(|s, _| s.rtl = true);
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("htf-minute"));
    send_key(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("htf-second"));

    // AccessKit SetValue + Increment in 12-hour mode preserves exact canonical hour.
    rt.update(|s, _| s.cycle = HourCycle::H12);
    rt.frame(1.0 / 60.0);
    assert!(rt.accessibility_action(
        "htf-minute",
        Action::SetValue,
        Some(ActionData::NumericValue(45.0))
    ));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.time.value(), TimeValue::new(14, 45, 45));
    assert!(rt.accessibility_action("htf-period", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.time.value(), TimeValue::new(2, 45, 45));

    // Read-only refuses edits while keeping focus navigation.
    rt.update(|s, _| {
        s.read_only = true;
        s.rtl = false;
    });
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "htf-hour");
    assert_eq!(focused_key(&rt).as_deref(), Some("htf-hour"));
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.time.value(), TimeValue::new(2, 45, 45));
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("htf-minute"));

    // Disabled marks spinbuttons disabled and rejects interaction.
    rt.update(|s, _| s.disabled = true);
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    let hour_dis = find_a11y(&tree, "htf-hour").expect("hour disabled");
    assert!(has_state(hour_dis, "disabled"));
}

#[test]
fn headless_date_picker_grid_aria_roving_nav_and_disabled_days() {
    struct App {
        picker: DatePickerState,
        selected: Vec<DateValue>,
        escapes: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().padding(8.0).child(
            DatePicker::new(&s.picker)
                .key("hdp")
                .today(DateValue::new(2026, 4, 15).unwrap())
                .min(DateValue::new(2026, 4, 10).unwrap())
                .max(DateValue::new(2026, 5, 20).unwrap())
                .is_disabled(|d| d.weekday() == Weekday::Sunday)
                .render_nav(|n| {
                    row().size(24.0, 24.0).child(text(n.action.default_text()).a11y_hidden())
                })
                .render_weekday(|w| {
                    row().size(28.0, 20.0).child(text(w.weekday.short_name()).a11y_hidden())
                })
                .render_day(|d| {
                    row()
                        .size(28.0, 24.0)
                        .child(text(format!("{}", d.day.date.day())).a11y_hidden())
                })
                .on_edit(|s: &mut App| &mut s.picker)
                .on_select(|s: &mut App, d| s.selected.push(d))
                .on_escape(|s: &mut App, _| s.escapes += 1)
                .build(),
        )
    }

    let start = DateValue::new(2026, 4, 15).unwrap();
    let mut rt = Runtime::new(
        App { picker: DatePickerState::new(Some(start)), selected: Vec::new(), escapes: 0 },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert_eq!(find_el(&rt, "hdp-grid").role, "grid");
    assert_eq!(find_el(&rt, "hdp-wd-0").role, "columnheader");
    assert_eq!(find_el(&rt, "hdp-wd-0").label.as_deref(), Some("Sunday"));
    assert_eq!(find_el(&rt, &day_key("hdp", start)).role, "gridcell");

    let tree = rt.accessibility_json();
    let heading = find_a11y(&tree, "hdp-heading").expect("heading");
    assert!(has_state(heading, "live-polite"));
    let today_cell = find_a11y(&tree, &day_key("hdp", start)).expect("today");
    assert_eq!(today_cell["current"], "date");

    // Prev month is disabled because min is 2026-04-10.
    let prev_m = find_a11y(&tree, "hdp-prev-month").expect("prev-month");
    assert!(has_state(prev_m, "disabled"));

    // Sunday 2026-04-12 is disabled via predicate -> selecting emits nothing.
    let sun = DateValue::new(2026, 4, 12).unwrap();
    let sun_cell = find_a11y(&tree, &day_key("hdp", sun)).expect("sunday");
    assert!(has_state(sun_cell, "disabled"));
    click_key(&mut rt, &day_key("hdp", sun));
    assert!(rt.state.selected.is_empty());

    // Keyboard navigation: focus April 15, move Right -> 16, Enter selects, Escape dismisses.
    click_key(&mut rt, &day_key("hdp", start));
    assert_eq!(rt.state.selected, vec![start]);
    send_key(&mut rt, Key::Right);
    let apr16 = DateValue::new(2026, 4, 16).unwrap();
    assert_eq!(focused_key(&rt).as_deref(), Some(day_key("hdp", apr16).as_str()));
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.picker.selected(), Some(apr16));
    assert_eq!(rt.state.selected, vec![start, apr16]);

    // End jumps to Saturday April 18.
    send_key(&mut rt, Key::End);
    assert_eq!(rt.state.picker.focused(), DateValue::new(2026, 4, 18).unwrap());

    // PageDown advances to May 18.
    send_key(&mut rt, Key::PageDown);
    assert_eq!(rt.state.picker.view_month(), CalendarMonth::new(2026, 5).unwrap());
    assert_eq!(rt.state.picker.focused(), DateValue::new(2026, 5, 18).unwrap());

    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.escapes, 1);
}

#[test]
fn headless_date_field_and_date_time_field_popovers_work_standalone() {
    struct App {
        date: DateFieldState,
        dt: DateTimeFieldState,
        dt_changes: Vec<Option<DateTimeValue>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("hdf")
            .label("Start date")
            .render_segment(|seg| {
                row().size(36.0, 20.0).child(text(seg.display.to_owned()).a11y_hidden())
            })
            .render_picker_button(|_| row().size(20.0, 20.0).child(text("v").a11y_hidden()))
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut layer);
        let dtf = DateTimeField::new(&s.dt)
            .key("hdt")
            .label("Due")
            .render_segment(|seg| {
                row().size(36.0, 20.0).child(text(seg.display.to_owned()).a11y_hidden())
            })
            .render_picker_button(|_| row().size(20.0, 20.0).child(text("v").a11y_hidden()))
            .on_edit(|s: &mut App| &mut s.dt)
            .on_change(|s: &mut App, v| s.dt_changes.push(v))
            .build_with_picker(&mut layer);
        root(col().padding(8.0).gap(12.0).child(df).child(dtf), layer)
    }

    let initial_date = DateValue::new(2026, 4, 15).unwrap();
    let initial_dt = DateTimeValue::new(initial_date, TimeValue::hm(14, 30).unwrap());
    let mut rt = Runtime::new(
        App {
            date: DateFieldState::new(Some(initial_date)),
            dt: DateTimeFieldState::new(Some(initial_dt)),
            dt_changes: Vec::new(),
        },
        view,
        (480.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Alt+Down on DateField opens its headless popover and focuses the current day.
    click_key(&mut rt, "hdf-year");
    rt.key(KeyEvent { key: Key::Down, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.date.is_picker_open());
    assert_eq!(focused_key(&rt).as_deref(), Some(day_key("hdf-calendar", initial_date).as_str()));

    // Escape closes popover and returns focus to the picker trigger button.
    send_key(&mut rt, Key::Escape);
    assert!(!rt.state.date.is_picker_open());
    assert_eq!(focused_key(&rt).as_deref(), Some("hdf-picker"));

    // Clicking DateTimeField's picker button opens calendar; selecting next day preserves 14:30.
    click_key(&mut rt, "hdt-picker");
    assert!(rt.state.dt.is_picker_open());
    send_key(&mut rt, Key::Right);
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.dt.is_picker_open());
    let expected =
        DateTimeValue::new(DateValue::new(2026, 4, 16).unwrap(), TimeValue::hm(14, 30).unwrap());
    assert_eq!(rt.state.dt.value(), Some(expected));
    assert_eq!(rt.state.dt_changes, vec![Some(expected)]);
    assert_eq!(focused_key(&rt).as_deref(), Some("hdt-picker"));
}

#[test]
fn headless_builders_render_with_zero_custom_slots() {
    struct App {
        t: TimeFieldState,
        d: DateFieldState,
        dt: DateTimeFieldState,
        p: DatePickerState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let body = col()
            .child(TimeField::new(&s.t).key("t0").build())
            .child(DateField::new(&s.d).key("d0").build(&mut layer))
            .child(DateTimeField::new(&s.dt).key("dt0").build())
            .child(DatePicker::new(&s.p).key("p0").build());
        root(body, layer)
    }
    let mut rt = Runtime::new(
        App {
            t: TimeFieldState::empty(),
            d: DateFieldState::empty(),
            dt: DateTimeFieldState::empty(),
            p: DatePickerState::default(),
        },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert_eq!(find_el(&rt, "t0").role, "group");
    assert_eq!(find_el(&rt, "t0-hour").role, "spinbutton");
    assert_eq!(find_el(&rt, "d0").role, "group");
    assert_eq!(find_el(&rt, "d0-year").role, "spinbutton");
    assert_eq!(find_el(&rt, "dt0").role, "group");
    assert_eq!(find_el(&rt, "dt0-minute").role, "spinbutton");
    assert_eq!(find_el(&rt, "p0-grid").role, "grid");
}

fn japanese_date_labels() -> DateLabels {
    DateLabels::new()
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
        .day("日")
        .hour("時")
        .minute("分")
        .second("秒")
        .period("午前/午後")
        .am("午前")
        .pm("午後")
        .empty("空")
        .year_placeholder("年年年年")
}

#[test]
fn headless_date_picker_and_fields_apply_japanese_labels_and_preserve_slot_labels() {
    struct App {
        picker: DatePickerState,
        custom_picker: DatePickerState,
        date: DateFieldState,
        empty_date: DateFieldState,
        time: TimeFieldState,
        dt: DateTimeFieldState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let ja = japanese_date_labels();
        let mut layer = Vec::new();
        let dp = DatePicker::new(&s.picker)
            .key("jdp")
            .labels(ja.clone())
            .build();
        let custom_dp = DatePicker::new(&s.custom_picker)
            .key("cdp")
            .labels(ja.clone())
            .render_nav(|n| {
                let custom = match n.action {
                    CalendarNavAction::PrevYear => "Custom PY",
                    CalendarNavAction::PrevMonth => "Custom PM",
                    CalendarNavAction::NextMonth => "Custom NM",
                    CalendarNavAction::NextYear => "Custom NY",
                };
                row().size(20.0, 20.0).label(custom).child(text(n.action.default_text()).a11y_hidden())
            })
            .render_weekday(|w| {
                row()
                    .size(20.0, 20.0)
                    .label(format!("Custom {}", w.weekday.short_name()))
                    .child(text(w.weekday.short_name()).a11y_hidden())
            })
            .render_day(|d| {
                row()
                    .size(20.0, 20.0)
                    .label(format!("Custom day {}", d.day.date.day()))
                    .child(text(d.day.date.day().to_string()).a11y_hidden())
            })
            .build();
        let df = DateField::new(&s.date)
            .key("jdf")
            .labels(ja.clone())
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut layer);
        let empty_df = DateField::new(&s.empty_date)
            .key("edf")
            .labels(ja.clone())
            .show_picker(false)
            .build(&mut layer);
        let tf = TimeField::new(&s.time)
            .key("jtf")
            .hour_cycle(HourCycle::H12)
            .show_seconds(true)
            .labels(ja.clone())
            .build();
        let dtf = DateTimeField::new(&s.dt)
            .key("jdt")
            .hour_cycle(HourCycle::H12)
            .labels(ja)
            .render_segment(|seg| {
                let mut el = row().size(28.0, 20.0).child(text(seg.display.to_owned()).a11y_hidden());
                if seg.segment == DateTimeSegment::Date(DateSegment::Year) {
                    el = el.label("Custom year slot");
                }
                el
            })
            .render_picker_button(|_| {
                row().size(20.0, 20.0).label("Custom trigger").child(text("v").a11y_hidden())
            })
            .on_date_picker_toggle(|_: &mut App, _| {})
            .build();
        root(
            col()
                .padding(8.0)
                .child(dp)
                .child(custom_dp)
                .child(df)
                .child(empty_df)
                .child(tf)
                .child(dtf),
            layer,
        )
    }

    let d = DateValue::new(2026, 4, 15).unwrap();
    let mut date_state = DateFieldState::new(Some(d));
    date_state.open_picker(None);
    let mut rt = Runtime::new(
        App {
            picker: DatePickerState::new(Some(d)),
            custom_picker: DatePickerState::new(Some(d)),
            date: date_state,
            empty_date: DateFieldState::empty(),
            time: TimeFieldState::new(TimeValue::new(15, 45, 10)),
            dt: DateTimeFieldState::new(Some(DateTimeValue::new(d, TimeValue::hm(9, 5).unwrap()))),
        },
        view,
        (600.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Localized headless DatePicker.
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("2026年4月")));
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("日")));
    assert_eq!(find_el(&rt, "jdp-grid").label.as_deref(), Some("カレンダー, 2026年4月"));
    assert_eq!(find_el(&rt, "jdp-prev-year").label.as_deref(), Some("前年"));
    assert_eq!(find_el(&rt, "jdp-prev-month").label.as_deref(), Some("前月"));
    assert_eq!(find_el(&rt, "jdp-next-month").label.as_deref(), Some("翌月"));
    assert_eq!(find_el(&rt, "jdp-next-year").label.as_deref(), Some("翌年"));
    assert_eq!(find_el(&rt, "jdp-wd-0").label.as_deref(), Some("日曜日"));
    assert_eq!(find_el(&rt, "jdp-wd-3").label.as_deref(), Some("水曜日"));
    assert_eq!(find_el(&rt, &day_key("jdp", d)).label.as_deref(), Some("2026年4月15日 (水曜日)"));

    // Custom render_nav, render_weekday, and render_day labels are NOT clobbered.
    assert_eq!(find_el(&rt, "cdp-prev-year").label.as_deref(), Some("Custom PY"));
    assert_eq!(find_el(&rt, "cdp-prev-month").label.as_deref(), Some("Custom PM"));
    assert_eq!(find_el(&rt, "cdp-next-month").label.as_deref(), Some("Custom NM"));
    assert_eq!(find_el(&rt, "cdp-next-year").label.as_deref(), Some("Custom NY"));
    assert_eq!(find_el(&rt, "cdp-wd-0").label.as_deref(), Some("Custom Su"));
    assert_eq!(find_el(&rt, &day_key("cdp", d)).label.as_deref(), Some("Custom day 15"));

    // Localized DateField segments, trigger button, and embedded calendar popover.
    assert_eq!(find_el(&rt, "jdf-year").label.as_deref(), Some("年"));
    assert_eq!(find_el(&rt, "jdf-month").label.as_deref(), Some("月"));
    assert_eq!(find_el(&rt, "jdf-day").label.as_deref(), Some("日"));
    assert_eq!(find_el(&rt, "jdf-picker").label.as_deref(), Some("日付を選択"));
    assert_eq!(find_el(&rt, "jdf-calendar-wd-0").label.as_deref(), Some("日曜日"));
    assert_eq!(find_el(&rt, "jdf-calendar-prev-month").label.as_deref(), Some("前月"));
    assert_eq!(
        find_el(&rt, &day_key("jdf-calendar", d)).label.as_deref(),
        Some("2026年4月15日 (水曜日)")
    );

    // Localized empty segment placeholder & a11y value, plus TimeField 12h period.
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("年年年年")));
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "edf-year").expect("empty year")["value"], "空");
    assert_eq!(find_el(&rt, "jtf-hour").label.as_deref(), Some("時"));
    assert_eq!(find_el(&rt, "jtf-minute").label.as_deref(), Some("分"));
    assert_eq!(find_el(&rt, "jtf-second").label.as_deref(), Some("秒"));
    assert_eq!(find_el(&rt, "jtf-period").label.as_deref(), Some("午前/午後"));
    assert_eq!(find_a11y(&tree, "jtf-period").expect("period")["value"], "午後");

    // Custom render_segment and render_picker_button labels are preserved while unset slots use DateLabels.
    assert_eq!(find_el(&rt, "jdt-year").label.as_deref(), Some("Custom year slot"));
    assert_eq!(find_el(&rt, "jdt-month").label.as_deref(), Some("月"));
    assert_eq!(find_el(&rt, "jdt-picker").label.as_deref(), Some("Custom trigger"));
}

#[test]
fn render_nav_receives_localized_nav_label() {
    struct App {
        picker: DatePickerState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let ja = japanese_date_labels().prev_year(String::from("前年"));
        col().padding(8.0).child(
            DatePicker::new(&s.picker)
                .key("navdp")
                .labels(ja)
                .render_nav(|nav| {
                    row()
                        .size(24.0, 24.0)
                        .label(nav.label)
                        .child(text(nav.label.to_owned()).a11y_hidden())
                })
                .build(),
        )
    }

    let d = DateValue::new(2026, 4, 15).unwrap();
    let mut rt = Runtime::new(
        App { picker: DatePickerState::new(Some(d)) },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert_eq!(find_el(&rt, "navdp-prev-year").label.as_deref(), Some("前年"));
    assert_eq!(find_el(&rt, "navdp-prev-month").label.as_deref(), Some("前月"));
    assert_eq!(find_el(&rt, "navdp-next-month").label.as_deref(), Some("翌月"));
    assert_eq!(find_el(&rt, "navdp-next-year").label.as_deref(), Some("翌年"));
    for expected in ["前年", "前月", "翌月", "翌年"] {
        assert!(
            rt.elements().iter().any(|e| e.text.as_deref() == Some(expected)),
            "expected render_nav to receive localized nav.label {expected:?}",
        );
    }
}
#[test]
fn date_field_picker_focus_ring_tracks_input_modality() {
    struct App {
        date: DateFieldState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("hdf")
            .label("Start date")
            .render_segment(|seg| {
                row().size(36.0, 20.0).child(text(seg.display.to_owned()).a11y_hidden())
            })
            .render_picker_button(|_| row().size(20.0, 20.0).child(text("v").a11y_hidden()))
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut layer);
        root(col().padding(8.0).child(df), layer)
    }
    let has_ring = |rt: &Runtime<App>| rt.elements().iter().any(|e| e.focused && e.focus_visible);
    let apr15 = DateValue::new(2026, 4, 15).unwrap();
    let apr16 = DateValue::new(2026, 4, 16).unwrap();
    let mut rt = Runtime::new(
        App { date: DateFieldState::new(Some(apr15)) },
        view,
        (480.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Mouse click opens popover without a focus ring; clicking a day closes without a ring.
    click_key(&mut rt, "hdf-picker");
    assert!(rt.state.date.is_picker_open());
    assert_eq!(focused_key(&rt).as_deref(), Some(day_key("hdf-calendar", apr15).as_str()));
    assert!(!has_ring(&rt), "mouse-opened picker must not show focus ring");

    click_key(&mut rt, &day_key("hdf-calendar", apr16));
    assert!(!rt.state.date.is_picker_open());
    assert_eq!(focused_key(&rt).as_deref(), Some("hdf-picker"));
    assert!(!has_ring(&rt), "clicking a day must not show focus ring on trigger");

    // Clicking outside scrim closes without a focus ring.
    click_key(&mut rt, "hdf-picker");
    assert!(rt.state.date.is_picker_open() && !has_ring(&rt));
    rt.pointer_down(460.0, 460.0);
    rt.pointer_up(460.0, 460.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.date.is_picker_open());
    assert_eq!(focused_key(&rt).as_deref(), Some("hdf-picker"));
    assert!(!has_ring(&rt), "outside scrim click must not show focus ring on trigger");

    // Keyboard open (Space) shows the focus ring; Escape returns focus with the ring.
    send_key(&mut rt, Key::Text(" ".into()));
    assert!(rt.state.date.is_picker_open());
    assert_eq!(focused_key(&rt).as_deref(), Some(day_key("hdf-calendar", apr16).as_str()));
    assert!(has_ring(&rt), "keyboard-opened picker must show focus ring");

    send_key(&mut rt, Key::Escape);
    assert!(!rt.state.date.is_picker_open());
    assert_eq!(focused_key(&rt).as_deref(), Some("hdf-picker"));
    assert!(has_ring(&rt), "Escape close must return focus with ring");
}
#[test]
fn date_field_segment_step_restores_focus_ring_after_click() {
    struct App {
        date: DateFieldState,
        ro: DateFieldState,
        blur_on_change: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let make = |key: &str, st: &DateFieldState| {
            DateField::new(st)
                .key(key)
                .label(key)
                .render_segment(|seg| {
                    row().size(36.0, 20.0).child(text(seg.display.to_owned()).a11y_hidden())
                })
                .show_picker(false)
        };
        let df = make("hdf", &s.date)
            .on_edit(|s: &mut App| &mut s.date)
            .on_change_tx(|s: &mut App, _, tx| if s.blur_on_change { tx.blur(); })
            .build(&mut layer);
        let rdf = make("rdf", &s.ro).read_only(true).on_edit(|s: &mut App| &mut s.ro).build(&mut layer);
        root(col().padding(8.0).gap(8.0).child(df).child(rdf), layer)
    }
    let has_ring = |rt: &Runtime<App>| rt.elements().iter().any(|e| e.focused && e.focus_visible);
    let d0 = DateValue::new(2026, 4, 15).unwrap();
    let mut rt = Runtime::new(
        App { date: DateFieldState::new(Some(d0)), ro: DateFieldState::new(Some(d0)), blur_on_change: false },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    click_key(&mut rt, "hdf-day");
    assert_eq!(focused_key(&rt).as_deref(), Some("hdf-day"));
    assert!(!has_ring(&rt));
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.date.value(), Some(DateValue::new(2026, 4, 16).unwrap()));
    assert!(has_ring(&rt), "ArrowUp stepping an editable segment must restore focus ring");

    click_key(&mut rt, "hdf-day");
    assert!(!has_ring(&rt));
    send_key(&mut rt, Key::Home);
    assert_eq!(rt.state.date.value(), Some(DateValue::new(2026, 4, 1).unwrap()));
    assert!(has_ring(&rt), "Home jumping an editable segment must restore focus ring");

    click_key(&mut rt, "rdf-day");
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.ro.value(), Some(d0));
    assert!(!has_ring(&rt), "read-only segment must not gain focus ring on ArrowUp");

    click_key(&mut rt, "hdf-day");
    rt.state.blur_on_change = true;
    send_key(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt), None, "tx.blur() in on_change_tx must not be overridden");
}
